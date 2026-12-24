//! Published history projection, attribution filters and before/after replay.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use crate::collections::refusal;
use crate::orientation::{
    HistoryOptions, apply_operations, changed_field, complete_receipt, invalid,
    javascript_control_number, trim_control, verify_records,
};
use crate::{ItemDocument, ListOptions, ListOutput, PmRustError};

/// Resolves the order using the selected projection's published default.
pub(crate) fn order(options: &HistoryOptions) -> Result<bool, PmRustError> {
    match options.order.as_deref() {
        Some("oldest_first") => Ok(false),
        Some("newest_first") => Ok(true),
        None => Ok(!options.full),
        Some(_) => Err(invalid("--order must be oldest_first or newest_first")),
    }
}

/// Preserves even large finite limits in output metadata.
pub(crate) fn limit(raw: Option<&str>) -> Result<Option<f64>, PmRustError> {
    raw.map(|raw| {
        let value = javascript_control_number(raw);
        if value.is_finite() && value >= 0.0 {
            Ok(value.floor())
        } else {
            Err(invalid("--limit must be a non-negative number"))
        }
    })
    .transpose()
}

/// Normalizes item spelling before looking up current or retained history.
pub(crate) fn normalize_id(raw: &str, settings: &Value) -> String {
    let lower = trim_control(raw).to_lowercase();
    let id = lower.strip_prefix('#').unwrap_or(&lower);
    let Some(raw_prefix) = settings["id_prefix"].as_str() else {
        return id.to_owned();
    };
    let raw_prefix = raw_prefix.to_lowercase();
    let prefix = raw_prefix
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let prefix = if prefix.is_empty() { "pm" } else { &prefix };
    let prefix = format!("{prefix}-");
    if id.starts_with(&prefix) {
        id.to_owned()
    } else {
        format!("{prefix}{id}")
    }
}

/// A compiled filter with OR within each dimension and AND across dimensions.
struct Provenance<'a> {
    /// Author-to-harness vocabulary and version.
    vocabulary: &'a Value,
    /// Dimensions declared by the basic vocabulary and workspace signals.
    dimensions: BTreeSet<&'a str>,
    /// Recorded or vocabulary-resolved harnesses.
    harnesses: BTreeSet<&'a str>,
    /// Recorded agent instances.
    instances: BTreeSet<&'a str>,
    /// Allowed values for each exact dimension.
    predicates: BTreeMap<String, BTreeSet<&'a str>>,
}

/// Trims repeatable CSV selectors with the published whitespace domain.
fn selectors(values: &[String]) -> BTreeSet<&str> {
    values
        .iter()
        .flat_map(|value| value.split(','))
        .map(trim_control)
        .filter(|value| !value.is_empty())
        .collect()
}

impl<'a> Provenance<'a> {
    /// Compiles configured declarations and rejects malformed predicates.
    fn compile(settings: &'a Value, options: &'a HistoryOptions) -> Result<Self, PmRustError> {
        let identity = &settings["agent_identity"];
        let mut dimensions = BTreeSet::from(["effort", "model", "role", "topic", "version"]);
        for signal in identity["harness_signals"].as_array().into_iter().flatten() {
            dimensions.extend(
                ["provenance_environment_keys", "provenance_resolvers"]
                    .into_iter()
                    .filter_map(|key| signal[key].as_object())
                    .flat_map(|object| object.keys().map(String::as_str))
                    .chain(
                        signal["provenance_unavailable_dimensions"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str),
                    )
                    .filter(|name| {
                        name.split('-').all(|segment| {
                            !segment.is_empty()
                                && segment
                                    .bytes()
                                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
                        })
                    }),
            );
        }
        let mut predicates: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
        for token in options
            .provenance_filter
            .iter()
            .flat_map(|raw| raw.split(','))
        {
            let Some((name, value)) = token.split_once('=') else {
                return Err(predicate_refusal(token));
            };
            let name = trim_control(name).to_lowercase();
            if !dimensions.contains(name.as_str()) {
                let name = if name.is_empty() {
                    trim_control(token)
                } else {
                    &name
                };
                let declared = dimensions.iter().copied().collect::<Vec<_>>().join(", ");
                return Err(refusal(
                    format!(
                        "Unknown provenance dimension \"{name}\". Declared dimensions: {declared}."
                    ),
                    2,
                    json!({"code":"unknown_provenance_dimension"}),
                ));
            }
            let value = trim_control(value);
            if value.is_empty() {
                return Err(predicate_refusal(token));
            }
            predicates.entry(name).or_default().insert(value);
        }
        Ok(Self {
            vocabulary: &identity["identity_vocabulary"],
            dimensions,
            harnesses: selectors(&options.harness),
            instances: selectors(&options.agent_instance),
            predicates,
        })
    }

    /// Returns the original recorded harness or an exact vocabulary alias.
    fn harness<'b>(&'b self, row: &'b Value) -> Option<(&'b str, &'static str)> {
        row["agent_harness"]
            .as_str()
            .filter(|value| !trim_control(value).is_empty())
            .map(|value| (value, "recorded"))
            .or_else(|| {
                let author = row["author"].as_str().unwrap_or("undefined");
                self.vocabulary["aliases"][author]
                    .as_str()
                    .filter(|value| !value.is_empty())
                    .map(|value| (value, "vocabulary"))
            })
    }

    /// Tests one row against every active selector.
    fn matches(&self, row: &Value) -> bool {
        (self.harnesses.is_empty()
            || self
                .harness(row)
                .is_some_and(|(value, _)| self.harnesses.contains(value)))
            && (self.instances.is_empty()
                || row["agent_instance"]
                    .as_str()
                    .is_some_and(|value| self.instances.contains(value)))
            && self.predicates.iter().all(|(dimension, allowed)| {
                row["agent_provenance"][dimension]["value"]
                    .as_str()
                    .is_some_and(|value| allowed.contains(value))
            })
    }

    /// Returns the persisted vocabulary version, defaulting to the base vocabulary.
    fn version(&self) -> Value {
        self.vocabulary
            .get("version")
            .cloned()
            .unwrap_or_else(|| json!(1))
    }

    /// Projects one attribution row, preserving absent and explicit null fields.
    fn row(&self, id: &str, entry: &Value, version: Option<u64>) -> Value {
        let mut row = json!({"item_id":id});
        if let Some(version) = version {
            row["version"] = json!(version);
        }
        copy_fields(&mut row, entry, &["ts", "op", "author", "author_source"]);
        let source = if let Some((harness, source)) = self.harness(entry) {
            row["agent_harness"] = json!(harness);
            source
        } else {
            "unresolved"
        };
        row["harness_source"] = json!(source);
        row["vocabulary_version"] = self.version();
        copy_fields(&mut row, entry, &["agent_instance"]);
        row["agent_provenance"] = entry
            .get("agent_provenance")
            .filter(|value| !value.is_null())
            .cloned()
            .unwrap_or_else(|| json!({}));
        copy_fields(&mut row, entry, &["message"]);
        row
    }

    /// Counts observed, unavailable and missing provenance across all selected rows.
    fn summary(&self, rows: &[(usize, &Value)]) -> Value {
        let mut dimensions = self.dimensions.clone();
        let mut unresolved = BTreeMap::new();
        let mut resolved = 0;
        for (_, row) in rows {
            dimensions.extend(
                row["agent_provenance"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(key, _)| key.as_str()),
            );
            if self.harness(row).is_some() {
                resolved += 1;
            } else {
                *unresolved
                    .entry(row.get("author").and_then(Value::as_str))
                    .or_insert(0) += 1;
            }
        }
        let mut authors: Vec<_> = unresolved.into_iter().collect();
        authors.sort_by(|(left, a), (right, b)| {
            b.cmp(a).then_with(|| {
                crate::collation::compare(left.unwrap_or_default(), right.unwrap_or_default())
            })
        });
        let authors: Vec<_> = authors
            .into_iter()
            .take(20)
            .map(|(author, entries)| {
                author.map_or_else(
                    || json!({"entries":entries}),
                    |author| json!({"author":author,"entries":entries}),
                )
            })
            .collect();
        let mut dimensions: Vec<_> = dimensions.into_iter().collect();
        dimensions.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
        let dimensions: Vec<_> = dimensions.into_iter().map(|dimension| {
            let mut observed = 0;
            let mut unavailable = 0;
            for (_, row) in rows {
                if let Some(value) = row["agent_provenance"].get(dimension) {
                    unavailable += usize::from(value.is_null());
                    observed += usize::from(!value.is_null());
                }
            }
            json!({"dimension":dimension,"observed":observed,"unavailable":unavailable,"legacy_missing":rows.len()-observed-unavailable})
        }).collect();
        json!({"entries":rows.len(),"vocabulary_version":self.version(),"harness":{"resolved":resolved,"unresolved":rows.len()-resolved,"unresolved_authors":authors},"dimensions":dimensions})
    }
}

/// Reports an invalid predicate while retaining the original token's spelling.
fn predicate_refusal(token: &str) -> PmRustError {
    refusal(
        format!(
            "Provenance predicate must use dimension=value; received \"{}\".",
            trim_control(token)
        ),
        2,
        json!({"code":"invalid_provenance_predicate"}),
    )
}

/// Copies only present properties, in the requested insertion order.
fn copy_fields(target: &mut Value, entry: &Value, fields: &[&str]) {
    for &field in fields {
        if let Some(value) = entry.get(field) {
            target[field] = value.clone();
        }
    }
}

/// Derives sorted changed fields from forward and source pointers.
fn changed_fields(patch: &[&Value], diff: bool) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut fields: Vec<_> = patch
        .iter()
        .flat_map(|row| {
            [
                row["path"].as_str(),
                row["from"].as_str().filter(|path| diff || !path.is_empty()),
            ]
            .into_iter()
            .flatten()
            .map(changed_field)
        })
        .filter(|name| seen.insert(name.clone()))
        .collect();
    fields.sort_by(|left, right| crate::collation::compare(left, right));
    fields
}

/// Emits the common timeline fields with the optional retained version address.
fn timeline(
    index: usize,
    version: Option<Value>,
    entry: &Value,
    count: usize,
    fields: &[String],
) -> Value {
    let mut row = json!({"index":index});
    if let Some(version) = version {
        row["version"] = version;
    }
    copy_fields(&mut row, entry, &["ts", "op", "author"]);
    row["patch_ops"] = json!(count);
    row["changed_fields"] = json!(fields);
    row
}

/// Projects an oracle-normalized compact row without exposing patch values.
fn compact(index: usize, version: Option<Value>, entry: &Value) -> Value {
    let patch: Vec<_> = entry["patch"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|op| op["op"].is_string() && op["path"].is_string())
        .collect();
    timeline(
        index,
        version,
        entry,
        patch.len(),
        &changed_fields(&patch, false),
    )
}

/// Reads the field exposed by the replay's root or item metadata.
fn diff_value<'a>(document: &'a Value, field: &str) -> Option<&'a Value> {
    match field {
        "root" => Some(document),
        "body" | "metadata" => document.get(field),
        field => document["metadata"].get(field),
    }
}

/// Replays from genesis while retaining diffs only for the selected window.
fn diffs(
    entries: &[Value],
    selected: &[(usize, &Value)],
    field: Option<&str>,
) -> Result<Vec<Value>, PmRustError> {
    let selected: BTreeSet<_> = selected.iter().map(|(index, _)| *index).collect();
    let mut result = Vec::new();
    if selected.is_empty() {
        return Ok(result);
    }
    let mut before = json!({"metadata":{},"body":""});
    // Records after the last selected one cannot change its values.
    let replayed = selected.last().map_or(0, |last| last + 1);
    for (index, entry) in entries.iter().enumerate().take(replayed) {
        let patch = entry["patch"]
            .as_array()
            .filter(|patch| {
                crate::history::patch_paths_are_strings(patch)
                    && patch
                        .iter()
                        .all(|op| op.get("from").is_none_or(Value::is_string))
            })
            .ok_or_else(|| {
                unsupported("History diffs require string patch paths in each record.")
            })?;
        let mut next = before.clone();
        let applied = apply_operations(&mut next, &entry["patch"]);
        // A JavaScript array takes properties that a JSON array cannot represent.
        if applied.is_some() && next["metadata"].is_array() {
            return Err(unsupported(
                "History diffs cannot replay metadata that became an array.",
            ));
        }
        let applied = applied.filter(|()| next["metadata"].is_object() && next["body"].is_string());
        let next = applied.map(|()| {
            json!({
                "metadata":std::mem::take(&mut next["metadata"]),
                "body":std::mem::take(&mut next["body"])
            })
        });
        let after = next.as_ref().unwrap_or(&before);
        if selected.contains(&index) {
            let patch: Vec<_> = patch.iter().collect();
            let mut fields = changed_fields(&patch, true);
            fields.retain(|name| field.is_none_or(|field| field == name));
            if fields.iter().any(|name| name == "__proto__") {
                return Err(unsupported(
                    "History diffs cannot show the inherited `__proto__` property.",
                ));
            }
            if field.is_none() || !fields.is_empty() {
                let changes: Vec<_> = fields
                    .iter()
                    .map(|name| {
                        let mut change = json!({"field":name});
                        for (key, document) in [("before", &before), ("after", after)] {
                            if let Some(value) = diff_value(document, name) {
                                change[key] = value.clone();
                            }
                        }
                        change
                    })
                    .collect();
                let mut row = timeline(index + 1, None, entry, patch.len(), &fields);
                row["changes"] = json!(changes);
                result.push(row);
            }
        }
        before = next.unwrap_or(before);
    }
    Ok(result)
}

/// Reports an input outside the certified history read contract.
pub(crate) fn unsupported(detail: &str) -> PmRustError {
    refusal(detail, 2, json!({"code":"unsupported_native_value"}))
}

/// Applies filtering, limiting, ordering, then projection to one immutable stream.
#[allow(clippy::too_many_lines)]
pub(crate) fn project(
    id: &str,
    entries: &[Value],
    item: Option<&ItemDocument>,
    settings: &Value,
    options: &HistoryOptions,
    window: (bool, Option<f64>),
    encoding: crate::read_output::OrientationEncoding,
) -> Result<ListOutput, PmRustError> {
    let (newest_first, limit) = window;
    let provenance = Provenance::compile(settings, options)?;
    let filtered: Vec<_> = entries
        .iter()
        .enumerate()
        .filter(|(_, row)| provenance.matches(row))
        .collect();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let kept = limit.map_or(filtered.len(), |value| value as usize);
    let selected = &filtered[filtered.len().saturating_sub(kept)..];

    let retained = entries
        .first()
        .is_some_and(|row| row["op"] == "history_compact_baseline");
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let offset = if retained {
        entries[0]["context"]["history_compaction"]["version_offset"]
            .as_f64()
            .filter(|offset| {
                *offset >= 0.0 && offset.fract() == 0.0 && *offset <= 9_007_199_254_740_991.0
            })
            .map(|offset| offset as u64)
            .filter(|offset| offset + entries.len() as u64 <= 9_007_199_254_740_991)
    } else {
        Some(0)
    };
    let (mode, key, omitted) = if options.full {
        ("full", "history", None)
    } else if options.provenance {
        ("provenance", "provenance_history", Some("patch_and_hashes"))
    } else {
        ("compact", "compact_history", Some("raw_history"))
    };
    let mut rows: Vec<_> = selected
        .iter()
        .map(|&(index, entry)| {
            let index = index + 1;
            let version = offset.map(|offset| offset + index as u64);
            match mode {
                "full" => entry.clone(),
                "provenance" => provenance.row(id, entry, version),
                _ => compact(index, retained.then(|| json!(version)), entry),
            }
        })
        .collect();
    if newest_first {
        rows.reverse();
    }
    let mut result = json!({"id":id});
    result[key] = Value::Array(rows);
    result["compact"] = json!(mode == "compact");
    result["projection"] = json!({"mode":mode,"row_key":key});
    result["omission_receipt"] = omitted.map_or_else(complete_receipt, |name| {
        json!({"has_omissions":true,"omitted_field_group_count":1,"omitted_field_groups":[{"name":name,"restore_with":"--full"}]})
    });
    result["count"] = json!(selected.len());
    result["total"] = json!(filtered.len());
    result["order"] = json!(if newest_first {
        "newest_first"
    } else {
        "oldest_first"
    });
    result["limit"] = json!(limit);
    if retained {
        result["version_addressing"] = json!({"offset":offset,"first_version":offset.map(|n|n+1),"last_version":offset.map(|n|n+entries.len() as u64)});
    }
    if options.provenance_summary {
        result["provenance_summary"] = provenance.summary(&filtered);
    }
    if options.diff || options.field.is_some() {
        let mut diffs = diffs(entries, selected, options.field.as_deref())?;
        if newest_first {
            diffs.reverse();
        }
        result["diff"] = json!(diffs);
    }
    if options.verify {
        if entries.iter().any(|entry| entry.get("bridge").is_some()) {
            return Err(unsupported(
                "Native history verification does not support bridge records. Use the published pm CLI.",
            ));
        }
        result["verification"] = verify_records(entries, item);
    }
    let collections = [key, "diff"];
    let rows = if options.diff || options.field.is_some() {
        &collections[..]
    } else {
        &collections[..1]
    };
    crate::read_output::apply_orientation_with_encoding(
        result.into(),
        &ListOptions {
            full: options.full,
            brief: options.compact,
            limit: options.limit.clone(),
            toon: options.toon,
            ..Default::default()
        },
        "history",
        rows,
        None,
        encoding,
    )
}
