//! Context ranking, focus packing, optional sections and omission receipts.
mod extension_health;
use extension_health::extension_health;
mod intent;
mod sections;
use crate::list_registry::Lifecycle;
use crate::orientation::{context_records, invalid, numeric, trim_control};
use crate::{ContextOptions, ListOutput, PmRustError, Workspace};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Platform home variable used by the published extension discovery convention.
#[cfg(windows)]
const HOME_VARIABLE: &str = "USERPROFILE";
/// Platform home variable used by the published extension discovery convention.
#[cfg(not(windows))]
const HOME_VARIABLE: &str = "HOME";

/// Reads a string member with an empty fallback.
fn text<'a>(item: &'a Value, name: &str) -> &'a str {
    item[name].as_str().unwrap_or_default()
}
/// Converts collection sizes and priorities into exact small floating values.
fn number(value: usize) -> f64 {
    json!(value).as_f64().unwrap_or_default()
}
/// Gets the number of array entries in one metadata collection.
fn count(item: &Value, name: &str) -> usize {
    item[name].as_array().map_or(0, Vec::len)
}
/// Compares timestamps after normalizing offsets.
fn date_compare(a: &str, b: &str) -> std::cmp::Ordering {
    match calendar_instant(a).zip(calendar_instant(b)) {
        Some((a, b)) if a != b => a.cmp(&b),
        _ => crate::collation::compare(a, b),
    }
}
/// Implements the structural status ordering before relevance scoring.
fn status_rank(item: &Value, lifecycle: &Lifecycle) -> u8 {
    let status = text(item, "status");
    if lifecycle.context_progress(status) {
        0
    } else if lifecycle.role(status, "active") {
        1
    } else if lifecycle.canonical(status) == "blocked" {
        2
    } else if lifecycle.canonical(status) == "draft" {
        3
    } else if lifecycle.role(status, "blocked") {
        5
    } else if lifecycle.terminal(status) {
        7
    } else {
        6
    }
}
/// Orders optional numeric or date fields with nulls last.
fn optional(a: &Value, b: &Value, date: bool) -> std::cmp::Ordering {
    match (a.is_null(), b.is_null()) {
        (true, true) => std::cmp::Ordering::Equal,
        (true, false) => std::cmp::Ordering::Greater,
        (false, true) => std::cmp::Ordering::Less,
        (false, false) => {
            if date {
                date_compare(
                    a.as_str().unwrap_or_default(),
                    b.as_str().unwrap_or_default(),
                )
            } else {
                a.as_f64()
                    .unwrap_or_default()
                    .total_cmp(&b.as_f64().unwrap_or_default())
            }
        }
    }
}
/// Returns recency from substantive history, release cohort or creation time.
fn recency(entries: &[Value], item: &Value) -> String {
    if !entries
        .iter()
        .all(|entry| rankable_timestamp(text(entry, "ts")))
    {
        return release_recency(item);
    }
    entries
        .iter()
        .filter_map(substantive_history_timestamp)
        .max_by_key(|timestamp| recency_key(timestamp))
        .map_or_else(|| release_recency(item), str::to_owned)
}

/// Applies the event index's millisecond-precision RFC 3339 admission rule.
fn rankable_timestamp(timestamp: &str) -> bool {
    use time::{OffsetDateTime, format_description::well_known::Rfc3339};

    let timestamp = crate::history::trim_evidence_line(timestamp);
    OffsetDateTime::parse(timestamp, &Rfc3339).is_ok()
        // The published index's Date.UTC month check treats year zero as 1900.
        && !timestamp.starts_with("0000-02-29")
        && matches!(timestamp.as_bytes()[10], b'T' | b't')
        && &timestamp.as_bytes()[17..19] != b"60"
        && timestamp.split_once('.').is_none_or(|(_, tail)| {
            tail.bytes()
                .take_while(u8::is_ascii_digit)
                .skip(3)
                .all(|digit| digit == b'0')
        })
}

/// Reads a deadline's instant in every stored spelling the agenda accepts.
fn deadline_key(item: &Value) -> (Option<i128>, String) {
    let raw = text(item, "deadline");
    let instant = calendar_instant(raw)
        .map(|at| i128::from(crate::mutation::claim_activity::epoch_millis(at)));
    (instant, raw.to_owned())
}

/// Equal parsed instants share a rank coordinate regardless of their original offset spelling.
fn recency_key(timestamp: &str) -> (Option<i128>, String) {
    let (instant, mut raw) = crate::list::timestamp_key(timestamp);
    if instant.is_some() {
        raw.clear();
    }
    (instant, raw)
}

/// Keeps the context ranking classification independent of the idle advisory.
fn substantive_history_timestamp(entry: &Value) -> Option<&str> {
    let substantive = match entry["event_class"].as_str() {
        Some("substantive") => true,
        Some("maintenance") => false,
        _ => {
            // Legacy records without a patch still supply recency in the published reader.
            let patch = entry["patch"].as_array().map_or(&[][..], Vec::as_slice);
            let op = text(entry, "op");
            if op == "update" && !crate::history::patch_paths_are_strings(patch) {
                return None;
            }
            let paths = patch.iter().filter_map(|row| row["path"].as_str());
            crate::history::classify_history_paths(op, paths) == "substantive"
        }
    };
    substantive.then(|| crate::history::trim_evidence_line(text(entry, "ts")))
}

/// Falls back to the release cohort, then to the item's creation date.
fn release_recency(item: &Value) -> String {
    let release = text(item, "release").trim_start_matches('v');
    let parts: Vec<_> = release.split('.').collect();
    if parts.len() >= 3 {
        let day = parts[2].split(['-', '+']).next().unwrap_or_default();
        let candidate = format!("{}-{:0>2}-{:0>2}T00:00:00.000Z", parts[0], parts[1], day);
        if crate::validate_timestamp(&candidate).is_ok() {
            return candidate;
        }
    }
    let created_at = crate::history::trim_evidence_line(text(item, "created_at"));
    let candidate = if created_at.len() == 10 {
        format!("{created_at}T00:00:00.000Z")
    } else {
        created_at.to_owned()
    };
    if rankable_timestamp(&candidate) {
        candidate
    } else {
        "1970-01-01T00:00:00.000Z".to_owned()
    }
}
/// Validated semantic and usage affinity resolved for one context reader.
#[derive(Default)]
struct Affinity {
    /// Required claimed items and softer lineage signals.
    claims: BTreeMap<String, f64>,
    /// Delivered-and-touched item signals, normalized within the retained ledger.
    usage: BTreeMap<String, f64>,
}
/// Reads at most the published ledger byte ceiling, dropping a clipped leading record.
fn usage_text(path: &std::path::Path) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let read = || {
        std::fs::File::open(path).and_then(|mut file| {
            file.metadata().and_then(|metadata| {
                let start = metadata.len().saturating_sub(262_144);
                file.seek(SeekFrom::Start(start)).and_then(|_| {
                    let mut bytes = Vec::new();
                    file.take(262_144)
                        .read_to_end(&mut bytes)
                        .map(|_| (bytes, start > 0))
                })
            })
        })
    };
    let Ok((bytes, clipped)) = read() else {
        return String::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    if clipped {
        text.split_once('\n')
            .map_or_else(String::new, |(_, tail)| tail.to_owned())
    } else {
        text.into_owned()
    }
}
/// Reads bounded session and feedback evidence without recording a new serving event.
#[allow(clippy::too_many_lines)]
fn affinity(workspace: &Workspace, identity: &crate::AuthorIdentity, now: &str) -> Affinity {
    let runtime = workspace.pm_root().join("runtime");
    let session = std::fs::read(runtime.join("session.json"))
        .ok()
        .and_then(|bytes| crate::strict_json::from_slice::<Value>(&bytes).ok())
        .unwrap_or(Value::Null);
    let key = identity.instance.clone().unwrap_or_else(|| {
        format!(
            "author-{}",
            &crate::history::sha256_digest(identity.author.as_bytes())[..24]
        )
    });
    let attribution = &session["semantic_attribution"][&key];
    let mut result = Affinity::default();
    let valid = matches!(
        text(attribution, "role"),
        "implementer" | "planner" | "release-operator"
    ) && matches!(text(attribution, "confidence"), "high" | "medium")
        && !text(attribution, "topic").is_empty()
        && attribution["rule_version"] == "v2"
        && attribution["active_item_ids"]
            .as_array()
            .is_some_and(|items| {
                items.len() <= 64
                    && items.iter().all(|id| {
                        id.as_str()
                            .is_some_and(|id| !id.is_empty() && id.len() <= 128)
                    })
            })
        && attribution["evidence"].as_array().is_some_and(|items| {
            items.len() <= 32
                && items
                    .iter()
                    .all(|entry| entry.as_str().is_some_and(|entry| entry.len() <= 128))
        });
    if valid {
        for id in attribution["active_item_ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .chain(attribution["focused_item_id"].as_str())
        {
            result.claims.insert(id.to_owned(), 1.0);
        }
        for evidence in attribution["evidence"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if let Some(id) = evidence.strip_prefix("lineage:") {
                result.claims.entry(id.to_owned()).or_insert(0.75);
            }
        }
    }
    if std::env::var("PM_CONTEXT_USAGE_DISABLED").as_deref() == Ok("1") {
        return result;
    }
    let raw = usage_text(&runtime.join("context-usage.jsonl"));
    let now = crate::list::timestamp_key(now).0.unwrap_or(0);
    let retained: Vec<Value> = raw
        .lines()
        .filter_map(|line| crate::strict_json::from_str::<Value>(line).ok())
        .filter(|event| {
            crate::list::timestamp_key(text(event, "at"))
                .0
                .is_some_and(|time| time >= now - 30 * 86_400_000)
        })
        .collect();
    let events: Vec<_> = retained
        .into_iter()
        .rev()
        .take(2048)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .filter(|event| text(event, "author") == identity.author.trim())
        .collect();
    let mut deliveries = BTreeMap::new();
    for event in &events {
        if event["kind"] == "delivery" && event["schema_version"] == 2 {
            deliveries.entry(text(event, "serve_id")).or_insert(event);
        }
    }
    let mut scores: BTreeMap<String, f64> = BTreeMap::new();
    for event in events.iter().filter(|event| {
        event["kind"] == "serve"
            && event["schema_version"] == 2
            && !text(event, "serve_id").is_empty()
    }) {
        let Some(delivery) = deliveries.get(text(event, "serve_id")) else {
            continue;
        };
        let served = crate::list::timestamp_key(text(event, "at")).0.unwrap_or(0);
        for row in event["rows"].as_array().into_iter().flatten() {
            if !delivery["delivered_item_ids"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|id| id == &row["id"])
            {
                continue;
            }
            let touch = events
                .iter()
                .filter(|event| event["kind"] == "touch" && event["item_id"] == row["id"])
                .find_map(|event| {
                    crate::list::timestamp_key(text(event, "at"))
                        .0
                        .filter(|time| *time >= served && *time - served <= 86_400_000)
                });
            if let Some(touch) = touch {
                #[allow(clippy::cast_precision_loss)]
                let age = ((now - touch) as f64 / 86_400_000.0).max(0.0);
                *scores.entry(text(row, "id").to_owned()).or_default() += (-age / 14.0).exp();
            }
        }
    }
    let maximum = scores.values().copied().fold(0.0, f64::max);
    // Every retained touch has finite age within thirty days, so a nonempty
    // score map has a strictly positive exponential maximum.
    result.usage = scores
        .into_iter()
        .map(|(id, score)| (id, 0.05 + 0.95 * score / maximum))
        .collect();
    result
}
/// Scores candidates using the published default weighted signal model.
#[allow(clippy::too_many_lines)]
fn ranked(
    recency: &BTreeMap<&str, usize>,
    items: &[Value],
    now: &str,
    lifecycle: &Lifecycle,
    author: &str,
    affinity: &Affinity,
) -> Vec<(Value, f64)> {
    let mut degrees: BTreeMap<String, usize> = BTreeMap::new();
    for item in items {
        let id = text(item, "id");
        let mut targets = Vec::new();
        if !text(item, "parent").trim().is_empty() {
            targets.push(text(item, "parent").trim());
        }
        targets.extend(
            item["dependencies"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|dep| text(dep, "id").trim())
                .filter(|id| !id.is_empty()),
        );
        for target in targets {
            *degrees.entry(id.to_owned()).or_default() += 1;
            *degrees.entry(target.to_owned()).or_default() += 1;
        }
    }
    let max_degree = number(degrees.values().copied().max().unwrap_or(0).max(1));
    let activities: Vec<_> = items
        .iter()
        .map(|item| {
            ["comments", "notes", "learnings", "test_runs"]
                .iter()
                .map(|name| count(item, name))
                .sum::<usize>()
        })
        .collect();
    let max_activity = number(activities.iter().copied().max().unwrap_or(0).max(1));
    let denominator = number(items.len().saturating_sub(1).max(1));
    let mut scored = Vec::new();
    let now_key = crate::list::timestamp_key(now).0;
    for (index, item) in items.iter().enumerate() {
        let assigned = !author.trim().is_empty()
            && text(item, "assignee")
                .trim()
                .eq_ignore_ascii_case(author.trim());
        let priority = item["priority"].as_f64().unwrap_or(0.0);
        let deadline = deadline_key(item).0;
        #[allow(clippy::cast_precision_loss)]
        let pressure = deadline.zip(now_key).map_or(0.0, |(deadline, now)| {
            let days = (deadline - now) as f64 / 86_400_000.0;
            if days <= 0.0 {
                1.0
            } else {
                1.0 / (1.0 + days / 30.0)
            }
        });
        let signals = [
            (
                if items.len() == 1 {
                    1.0
                } else {
                    1.0 - number(index) / denominator
                },
                0.4,
            ),
            (
                if items.len() == 1 {
                    1.0
                } else {
                    1.0 - number(*recency.get(text(item, "id")).unwrap_or(&0)) / denominator
                },
                0.35,
            ),
            (number(activities[index]) / max_activity, 0.25),
            (
                number(*degrees.get(text(item, "id")).unwrap_or(&0)) / max_degree,
                0.15,
            ),
            (
                affinity
                    .claims
                    .get(text(item, "id"))
                    .copied()
                    .unwrap_or_else(|| {
                        if lifecycle.context_progress(text(item, "status")) {
                            1.0
                        } else if assigned {
                            0.75
                        } else {
                            0.0
                        }
                    }),
                0.6,
            ),
            (1.0 - priority.clamp(0.0, 4.0) / 4.0, 0.35),
            (
                match text(item, "risk").trim().to_lowercase().as_str() {
                    "high" | "critical" => 1.0,
                    "medium" => 0.5,
                    "low" => 0.1,
                    _ => 0.0,
                },
                0.2,
            ),
            (pressure, 0.45),
            (
                (number(count(item, "comments") + count(item, "notes") + count(item, "learnings"))
                    / 5.0)
                    .min(1.0),
                0.25,
            ),
            (if assigned { 1.0 } else { 0.0 }, 0.2),
        ];
        let total = signals.iter().map(|(_, weight)| weight).sum::<f64>();
        let mut weighted = signals
            .iter()
            .map(|(value, weight)| value * weight)
            .sum::<f64>();
        let mut total = total;
        if let Some(usage) = affinity.usage.get(text(item, "id")) {
            weighted += usage * 0.3;
            total += 0.3;
        }
        let score = weighted / total;
        scored.push((item.clone(), score));
    }
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    scored
}
/// Selects identities by marginal score density with the context redundancy penalty.
fn pack(candidates: &[(Value, f64)], budget: usize, required: &BTreeSet<String>) -> Vec<Value> {
    let mut remaining = budget;
    let mut represented = BTreeSet::new();
    let mut candidates: Vec<_> = candidates.iter().enumerate().collect();
    let mut included = Vec::new();
    candidates.retain(|(rank, (item, _))| {
        if !required.contains(text(item, "id")) {
            return true;
        }
        let cost = crate::stringify_json(&json!({"id":item["id"],"title":item["title"]}), false)
            .len()
            .div_ceil(4)
            .max(1);
        if cost <= remaining {
            included.push((*rank, item.clone()));
            remaining -= cost;
            represented.insert(
                if text(item, "parent").trim().is_empty() {
                    text(item, "type")
                } else {
                    text(item, "parent").trim()
                }
                .to_owned(),
            );
        }
        false
    });

    loop {
        let mut best = None;
        for (index, (_, (item, score))) in candidates.iter().enumerate() {
            let cost =
                crate::stringify_json(&json!({"id":item["id"],"title":item["title"]}), false)
                    .len()
                    .div_ceil(4)
                    .max(1);
            if cost > remaining {
                continue;
            }
            let cluster = if text(item, "parent").trim().is_empty() {
                text(item, "type")
            } else {
                text(item, "parent").trim()
            };
            let density = score
                * if represented.contains(cluster) {
                    0.55
                } else {
                    1.0
                }
                / number(cost);
            if best.is_none_or(|(_, best_density, _)| density > best_density) {
                best = Some((index, density, cost));
            }
        }
        let Some((index, _, cost)) = best else {
            break;
        };
        let (rank, (item, _)) = candidates.remove(index);
        represented.insert(
            if text(item, "parent").trim().is_empty() {
                text(item, "type")
            } else {
                text(item, "parent").trim()
            }
            .to_owned(),
        );
        included.push((rank, item.clone()));
        remaining -= cost;
    }
    included.sort_by_key(|(rank, _)| *rank);
    included.into_iter().map(|(_, item)| item).collect()
}
/// Resolves unresolved forward and inverse blocker identities in stable lexical order.
fn blockers(item: &Value, corpus: &[Value], lifecycle: &Lifecycle) -> Vec<String> {
    blocker_ids(item, corpus, lifecycle, false)
}
/// Resolves blocker identities, optionally retaining resolved fallback evidence.
fn blocker_ids(
    item: &Value,
    corpus: &[Value],
    lifecycle: &Lifecycle,
    include_resolved: bool,
) -> Vec<String> {
    let mut ids = BTreeMap::new();
    let scalar = text(item, "blocked_by").trim();
    if !scalar.is_empty() && !scalar.eq_ignore_ascii_case("no-active-blocker") {
        ids.insert(scalar.to_lowercase(), scalar.to_owned());
    }
    for dep in item["dependencies"].as_array().into_iter().flatten() {
        if matches!(
            text(dep, "kind")
                .trim()
                .to_lowercase()
                .replace('-', "_")
                .as_str(),
            "blocked_by" | "depends_on"
        ) {
            let id = text(dep, "id").trim();
            if id.is_empty() || id.eq_ignore_ascii_case("no-active-blocker") {
                continue;
            }
            ids.entry(id.to_lowercase())
                .or_insert_with(|| id.to_owned());
        }
    }
    for other in corpus {
        for dep in other["dependencies"].as_array().into_iter().flatten() {
            if text(dep, "kind").trim().eq_ignore_ascii_case("blocks")
                && text(dep, "id")
                    .trim()
                    .eq_ignore_ascii_case(text(item, "id").trim())
            {
                ids.entry(text(other, "id").to_lowercase())
                    .or_insert_with(|| text(other, "id").to_owned());
            }
        }
    }
    ids.into_iter()
        .filter_map(|(key, id)| {
            let target = corpus
                .iter()
                .find(|item| text(item, "id").trim().to_lowercase() == key);
            if !include_resolved
                && target.is_some_and(|item| lifecycle.terminal(text(item, "status")))
            {
                None
            } else {
                Some(target.map_or(id, |item| text(item, "id").to_owned()))
            }
        })
        .collect()
}
/// Projects the stable focus fields and dependency blocking receipt.
fn focus(
    item: &Value,
    corpus: &[Value],
    blocked: &BTreeSet<String>,
    lifecycle: &Lifecycle,
) -> Value {
    let mut result = json!({"id":item["id"],"title":item["title"],"type":item["type"],"status":item["status"],"priority":item["priority"],"order":item["order"],"deadline":item["deadline"],"assignee":item["assignee"],"tags":item["tags"],"updated_at":item["updated_at"],"parent":if text(item,"parent").trim().is_empty(){Value::Null}else{json!(text(item,"parent").trim())}});
    if blocked.contains(text(item, "id")) {
        result["blocked"] = json!(true);
        result["blocker_ids"] = json!(blockers(item, corpus, lifecycle));
    }
    result
}
/// Reports whether any descendant remains nonterminal, with cycle protection.
fn container(id: &str, corpus: &[Value], lifecycle: &Lifecycle) -> bool {
    let mut pending = vec![id];
    let mut seen = BTreeSet::new();
    while let Some(id) = pending.pop() {
        if !seen.insert(id.to_lowercase()) {
            continue;
        }
        for child in corpus
            .iter()
            .filter(|item| text(item, "parent").trim().eq_ignore_ascii_case(id))
        {
            if !lifecycle.terminal(text(child, "status")) {
                return true;
            }
            pending.push(text(child, "id"));
        }
    }
    false
}
/// Produces the UTC calendar day of a valid timestamp.
fn utc_day(value: &str) -> String {
    calendar_instant(value).map_or_else(
        || value.get(..10).unwrap_or_default().to_owned(),
        |date| date.date().to_string(),
    )
}
/// Formats an absolute instant using the oracle's millisecond UTC spelling.
fn calendar_timestamp(date: time::OffsetDateTime) -> String {
    let date = date.to_offset(time::UtcOffset::UTC);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        date.year(),
        u8::from(date.month()),
        date.day(),
        date.hour(),
        date.minute(),
        date.second(),
        date.millisecond()
    )
}
/// Parses the stored calendar timestamp at JavaScript's millisecond precision.
fn calendar_instant(raw: &str) -> Option<time::OffsetDateTime> {
    use crate::mutation::claim_activity::{
        epoch_millis, parse_mail_date, parse_stored_timestamp_in_zone,
    };
    let trimmed = trim_control(raw);
    if trimmed != raw {
        let rest = trimmed.trim_start_matches(|c| matches!(c, '0'..='9' | '+' | '-'));
        // JavaScript rejects a line separator behind the date or directly before its digits.
        let separators = ['\u{2028}', '\u{2029}'];
        let (before, after) = raw.split_once(trimmed).unwrap_or_default();
        if after.contains(separators) || rest != trimmed && before.ends_with(separators) {
            return None;
        }
        return match rest.chars().next() {
            None => calendar_instant(&format!("{trimmed}T00:00:00")),
            // A colon is an ISO separator only behind leading padding.
            Some(c)
                if rest != trimmed
                    && (c.is_ascii_alphabetic() || c == ':' && !raw.starts_with(trimmed)) =>
            {
                None
            }
            Some(_) => calendar_instant(trimmed),
        };
    }
    let millis = time::OffsetDateTime::parse(raw, &time::format_description::well_known::Rfc3339)
        .ok()
        .filter(|_| raw.as_bytes().get(10) == Some(&b'T') && raw.get(17..19) != Some("60"))
        .map(epoch_millis)
        .or_else(|| parse_stored_timestamp_in_zone(raw, jiff::tz::TimeZone::system))
        .or_else(|| parse_mail_date(raw))?;
    time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(millis) * 1_000_000).ok()
}
/// Zone abbreviations and retired names that Intl accepts and IANA lacks.
const CALENDAR_ZONE_ALIASES: &str = include_str!("orientation_context/calendar_zones.tsv");
/// Uses the event's zone for timed dates, retaining the UTC fallback for unknown names.
fn event_day(event: &Value, at: &str) -> String {
    use jiff::tz::{TimeZone, TimeZoneDatabase};
    if event["all_day"] == true {
        return at.get(..10).unwrap_or_default().to_owned();
    }
    let Some(at) = calendar_instant(at).and_then(|instant| {
        jiff::Timestamp::from_millisecond(crate::mutation::claim_activity::epoch_millis(instant))
            .ok()
    }) else {
        return utc_day(at);
    };
    let zone = text(event, "timezone");
    let minus = zone.strip_prefix('−').map(|digits| format!("-{digits}"));
    let zone = minus.as_deref().unwrap_or(zone);
    let zone = CALENDAR_ZONE_ALIASES
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .find(|(alias, _)| alias.eq_ignore_ascii_case(zone))
        .map_or(zone, |(_, name)| name);
    let db = TimeZoneDatabase::bundled();
    let tz = if zone.starts_with(['+', '-'])
        && matches!(
            zone.as_bytes(),
            [_, _, _] | [_, _, _, _, _] | [_, _, _, b':', _, _]
        ) {
        jiff::fmt::temporal::DateTimeParser::new().parse_time_zone_with(&db, zone)
    } else {
        db.get(zone)
    };
    tz.unwrap_or(TimeZone::UTC)
        .to_datetime(at)
        .date()
        .to_string()
}
/// Maps the published weekday tokens onto Monday-based UTC offsets.
fn weekday_index(token: &str) -> Option<u8> {
    ["mon", "tue", "wed", "thu", "fri", "sat", "sun"]
        .iter()
        .position(|day| *day == token)
        .and_then(|index| u8::try_from(index).ok())
}
/// Validates and normalizes every scheduled field before the item enters context.
pub(crate) fn normalize_context_schedule(item: &mut serde_json::Map<String, Value>) -> Option<()> {
    if let Some(deadline) = item.get("deadline") {
        calendar_instant(deadline.as_str()?)?;
    }
    if let Some(reminders) = item.get_mut("reminders") {
        for reminder in reminders.as_array_mut()? {
            calendar_instant(text(reminder, "at"))?;
            let message = trim_control(text(reminder, "text"));
            if message.is_empty() {
                return None;
            }
            reminder["text"] = json!(message);
        }
    }
    item.get_mut("events")
        .map_or(Some(()), normalize_context_events)
}
/// Validates and normalizes one recurrence rule against its event's start.
fn normalize_context_rule(
    rule: &mut Value,
    start: time::OffsetDateTime,
    start_raw: &str,
) -> Option<()> {
    let rule = rule.as_object_mut()?;
    let freq = trim_control(rule.get("freq")?.as_str()?).to_lowercase();
    if !matches!(freq.as_str(), "daily" | "weekly" | "monthly" | "yearly") {
        return None;
    }
    rule["freq"] = json!(freq);
    for key in ["interval", "count"] {
        if let Some(value) = rule.get(key)
            && value.as_u64()? == 0
        {
            return None;
        }
    }
    if rule.get("interval") == Some(&json!(1)) {
        rule.shift_remove("interval");
    }
    if let Some(until) = rule.get_mut("until") {
        // The published reader checks a date as written and trims it afterwards.
        let raw = until.as_str()?;
        let trimmed = trim_control(raw);
        if calendar_instant(raw)? < start || date_compare(trimmed, start_raw).is_lt() {
            return None;
        }
        *until = json!(trimmed);
    }
    for key in ["by_weekday", "by_month_day", "exdates"] {
        let Some(values) = rule.get_mut(key) else {
            continue;
        };
        let mut unique = Vec::new();
        for value in values.as_array()? {
            let value = match key {
                "by_weekday" => {
                    let token = trim_control(value.as_str()?).to_lowercase();
                    weekday_index(&token)?;
                    json!(token)
                }
                "by_month_day" => json!(value.as_u64().filter(|n| (1..=31).contains(n))?),
                _ => {
                    let at = value.as_str()?;
                    calendar_instant(at)?;
                    json!(trim_control(at))
                }
            };
            if !unique.contains(&value) {
                unique.push(value);
            }
        }
        if unique.is_empty() {
            rule.shift_remove(key);
        } else {
            *values = json!(unique);
        }
    }
    Some(())
}
/// Validates and normalizes hand-edited events before the item enters context.
fn normalize_context_events(events: &mut Value) -> Option<()> {
    let events = events.as_array_mut()?;
    for event in &mut *events {
        let start_raw = text(event, "start_at").to_owned();
        let start = calendar_instant(&start_raw)?;
        if let Some(end) = event.get("end_at") {
            let end = end.as_str()?;
            if !calendar_instant(end)?
                .cmp(&start)
                .then_with(|| crate::collation::compare(end, &start_raw))
                .is_gt()
            {
                return None;
            }
        }
        for key in ["title", "description", "location", "timezone"] {
            if let Some(value) = event.get_mut(key) {
                let trimmed = trim_control(value.as_str()?);
                if trimmed.is_empty() {
                    return None;
                }
                *value = json!(trimmed);
            }
        }
        if event
            .get("all_day")
            .is_some_and(|value| !value.is_boolean())
        {
            return None;
        }
        if let Some(rule) = event.get_mut("recurrence") {
            normalize_context_rule(rule, start, &start_raw)?;
        }
    }
    events.sort_by(|a, b| {
        let by = |key| crate::collation::compare(text(a, key), text(b, key));
        date_compare(text(a, "start_at"), text(b, "start_at"))
            .then_with(|| by("end_at").then_with(|| by("title")))
            .then_with(|| (a["all_day"] == true).cmp(&(b["all_day"] == true)))
            .then_with(|| {
                by("timezone")
                    .then_with(|| by("location"))
                    .then_with(|| by("description"))
            })
            .then_with(|| {
                crate::collation::compare(
                    &crate::stringify_json(&a["recurrence"], false),
                    &crate::stringify_json(&b["recurrence"], false),
                )
            })
    });
    Some(())
}
/// Expands the published UTC rules from the original start, with 1,000 steps
/// and emitted rows per event, and a 365-day window exclusive at the far end.
/// Daily steps by days, weekly anchors on Monday, monthly selects month days,
/// and yearly uses the same month as the start. Missing days are skipped.
/// Filters and exclusions precede count; eligible past occurrences spend count.
/// Until is inclusive. Daily preserves the first timestamp spelling, even when
/// that prevents a canonicalized exclusion from matching it. Duration is elapsed
/// time. Timezone affects the timed row's date only, with UTC fallback.
#[allow(
    clippy::too_many_lines,
    reason = "The shared candidate loop keeps filter and count ordering together"
)]
fn event_dates(event: &Value, now: &str) -> Vec<String> {
    let start_raw = text(event, "start_at");
    let Some(rule) = event.get("recurrence").filter(|rule| rule.is_object()) else {
        return vec![start_raw.to_owned()];
    };
    let Some(start) = calendar_instant(start_raw) else {
        return Vec::new();
    };
    let now_raw = now;
    let Some(now) = calendar_instant(now) else {
        return Vec::new();
    };
    let until_raw = text(rule, "until");
    let until = calendar_instant(until_raw);
    let end = now.saturating_add(time::Duration::days(365));
    let end_raw = calendar_timestamp(end);
    let weekday = start.weekday().number_days_from_monday();
    let monday = start.date() - time::Duration::days(i64::from(weekday));
    let weekdays = rule["by_weekday"].as_array();
    let month_days = rule["by_month_day"].as_array();
    let freq = text(rule, "freq");
    let mut days = match freq {
        "daily" => vec![0],
        "weekly" => weekdays.map_or_else(
            || vec![weekday],
            |days| {
                days.iter()
                    .filter_map(Value::as_str)
                    .filter_map(weekday_index)
                    .collect()
            },
        ),
        _ => month_days.map_or_else(
            || vec![start.day()],
            |days| {
                days.iter()
                    .filter_map(Value::as_u64)
                    .filter_map(|day| u8::try_from(day).ok())
                    .collect()
            },
        ),
    };
    days.sort_unstable();
    days.dedup();
    // Exdates compare by instant: the first daily occurrence keeps the raw spelling of
    // the start, which may carry another UTC offset than the exclusion.
    let excluded: BTreeSet<_> = rule["exdates"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(calendar_instant)
        .collect();
    let mut output = Vec::new();
    let mut produced = 0u64;
    let interval =
        i64::from(u32::try_from(rule["interval"].as_u64().unwrap_or(1)).unwrap_or(u32::MAX));
    let day_step = match freq {
        "daily" => Some((start.date(), 1)),
        "weekly" => Some((monday, 7)),
        _ => None,
    };
    let month_step = if freq == "yearly" { 12 } else { 1 };
    // Since 2026.12.26 the published calendar expands a series from the index of the
    // window start, so an old series still reaches the window. A `count` on a rule
    // without weekday, month-day or exdate filters (daily, weekly, or a start day that
    // every month holds) then counts only the occurrences from that index on; any other
    // counted rule expands from its series start.
    let monday_midnight = start
        .replace_date(monday)
        .replace_time(time::Time::MIDNIGHT);
    let window_index = match freq {
        "daily" => whole_periods(now - start, interval * 86_400),
        "weekly" => whole_periods(now - monday_midnight, interval * 7 * 86_400),
        _ => (i64::from(now.year() - start.year()) * 12
            + (now.month() as i64 - start.month() as i64))
            .div_euclid(interval),
    }
    .max(0);
    let unfiltered = rule.get("by_weekday").is_none()
        && rule.get("by_month_day").is_none()
        && rule.get("exdates").is_none();
    let counted_from_window = unfiltered && (day_step.is_some() || start.day() <= 28);
    let budget = match rule["count"].as_u64() {
        None => u64::MAX,
        Some(count) if counted_from_window => {
            count.saturating_sub(u64::try_from(window_index).unwrap_or_default())
        }
        Some(count) => count,
    };
    let first_step = if rule["count"].as_u64().is_none() || counted_from_window {
        window_index
    } else {
        0
    };
    for step in first_step..first_step + 1000 {
        for &day in &days {
            let stride = step * interval;
            let date = if let Some((base, unit)) = day_step {
                let Some(date) =
                    base.checked_add(time::Duration::days(stride * unit + i64::from(day)))
                else {
                    return output;
                };
                date
            } else {
                let month = i64::from(u8::from(start.month()) - 1) + stride * month_step;
                let year = i64::from(start.year()) + month.div_euclid(12);
                let month = time::Month::January
                    .nth_next(month.rem_euclid(12).try_into().unwrap_or_default());
                // Date.UTC interprets years 0 through 99 as 1900 through 1999,
                // which fail the oracle's round-trip check (monthly first pivots the month).
                if !(0..=9999).contains(&year) || (freq == "yearly" && year < 100) {
                    continue;
                }
                let year =
                    i32::try_from(if year < 100 { year + 1900 } else { year }).unwrap_or_default();
                let Ok(date) = time::Date::from_calendar_date(year, month, day) else {
                    continue;
                };
                date
            };
            let candidate = start.replace_date(date);
            if weekdays.is_some_and(|days| {
                !days.iter().any(|day| {
                    day.as_str().and_then(weekday_index)
                        == Some(candidate.weekday().number_days_from_monday())
                })
            }) || month_days.is_some_and(|days| {
                !days
                    .iter()
                    .any(|day| day.as_u64() == Some(u64::from(candidate.day())))
            }) {
                continue;
            }
            let at = if freq == "daily" && step == 0 {
                start_raw.to_owned()
            } else {
                calendar_timestamp(candidate)
            };
            let compare = |instant, raw| {
                candidate
                    .cmp(&instant)
                    .then_with(|| crate::collation::compare(&at, raw))
            };
            if compare(start, start_raw).is_lt() {
                continue;
            }
            if until.is_some_and(|until| compare(until, until_raw).is_gt())
                || !compare(end, &end_raw).is_lt()
            {
                return output;
            }
            if excluded.contains(&candidate) {
                continue;
            }
            if produced >= budget {
                return output;
            }
            produced += 1;
            if !compare(now, now_raw).is_lt() {
                output.push(at);
            }
            if output.len() >= 1000 {
                return output;
            }
        }
    }
    output
}

/// Counts the whole periods of `period_seconds` that lie between a series anchor and a
/// later instant, as the published calendar's `indexAt` does.
fn whole_periods(elapsed: time::Duration, period_seconds: i64) -> i64 {
    let period = period_seconds.saturating_mul(1000);
    if period <= 0 {
        return 0;
    }
    let milliseconds = elapsed.whole_milliseconds();
    let whole =
        i64::try_from(milliseconds).unwrap_or(if milliseconds < 0 { i64::MIN } else { i64::MAX });
    whole.div_euclid(period)
}
/// Renders the recurrence metadata in the published deterministic field order.
fn recurrence_summary(rule: &Value) -> Value {
    if !rule.is_object() {
        return Value::Null;
    }
    let mut parts = vec![format!("freq={}", text(rule, "freq"))];
    for key in ["interval", "count", "until"] {
        if let Some(value) = rule.get(key) {
            parts.push(format!(
                "{key}={}",
                value
                    .as_str()
                    .map_or_else(|| crate::stringify_json(value, false), ToString::to_string)
            ));
        }
    }
    for key in ["by_weekday", "by_month_day", "exdates"] {
        if let Some(values) = rule[key].as_array().filter(|values| !values.is_empty()) {
            let mut values = values.clone();
            values.sort_by(|a, b| match key {
                "by_weekday" => weekday_index(a.as_str().unwrap_or_default())
                    .cmp(&weekday_index(b.as_str().unwrap_or_default())),
                "by_month_day" => a.as_i64().cmp(&b.as_i64()),
                _ => crate::collation::compare(
                    a.as_str().unwrap_or_default(),
                    b.as_str().unwrap_or_default(),
                ),
            });
            parts.push(format!(
                "{key}={}",
                values
                    .iter()
                    .map(|value| value
                        .as_str()
                        .map_or_else(|| crate::stringify_json(value, false), ToString::to_string))
                    .collect::<Vec<_>>()
                    .join("|")
            ));
        }
    }
    json!(parts.join(","))
}
/// Retains recurring duration while projecting an occurrence's end instant.
fn event_end(event: &Value, at: &str) -> Value {
    if event["recurrence"].is_object()
        && let Some(((start, end), at)) = calendar_instant(text(event, "start_at"))
            .zip(calendar_instant(text(event, "end_at")))
            .zip(calendar_instant(at))
        && end > start
        && let Some(end) = at.checked_add(end - start)
    {
        return json!(calendar_timestamp(end));
    }
    event["end_at"].clone()
}
/// Builds future deadline and reminder rows in the default unbounded agenda window.
fn agenda(
    corpus: &[Value],
    focus_ids: &BTreeSet<String>,
    now: &str,
    limit: usize,
    lifecycle: &Lifecycle,
) -> (Value, Vec<Value>) {
    let mut rows = Vec::new();
    for item in corpus {
        let mut events = Vec::new();
        if !text(item, "deadline").is_empty() {
            events.push((
                text(item, "deadline").to_owned(),
                "deadline",
                Value::Null,
                None,
            ));
        }
        for reminder in item["reminders"].as_array().into_iter().flatten() {
            events.push((
                text(reminder, "at").to_owned(),
                "reminder",
                reminder["text"].clone(),
                None,
            ));
        }
        for event in item["events"].as_array().into_iter().flatten() {
            // One event's dates ascend, so only its first `limit` rows can survive the shared cap.
            for at in event_dates(event, now).into_iter().take(limit) {
                events.push((at, "event", event["description"].clone(), Some(event)));
            }
        }
        for (at, kind, message, event) in events {
            if date_compare(&at, now).is_lt() {
                continue;
            }
            let mut row = json!({"at":at,"date":utc_day(&at),"kind":kind,"reminder_text":message,"event_title":null,"event_end":null,"event_location":null,"event_all_day":null,"event_timezone":null,"event_recurring":null,"event_recurrence_rule":null,"item_id":item["id"],"item_title":item["title"],"item_type":item["type"],"item_status":item["status"],"item_priority":item["priority"],"item_assignee":item["assignee"],"item_deadline":item["deadline"],"item_tags":item["tags"]});
            if let Some(event) = event {
                row["event_title"] = event
                    .get("title")
                    .cloned()
                    .unwrap_or_else(|| item["title"].clone());
                row["event_end"] = event_end(event, &at);
                row["event_location"] = event["location"].clone();
                row["event_all_day"] = event["all_day"].clone();
                row["event_timezone"] = event["timezone"].clone();
                row["event_recurring"] = json!(event["recurrence"].is_object());
                row["event_recurrence_rule"] = recurrence_summary(&event["recurrence"]);
                row["date"] = json!(event_day(event, &at));
            }
            rows.push((row, item["priority"].as_u64().unwrap_or_default()));
        }
    }
    rows.sort_by(|(a, ap), (b, bp)| {
        date_compare(text(a, "at"), text(b, "at"))
            .then_with(|| ap.cmp(bp))
            .then_with(|| crate::collation::compare(text(a, "item_id"), text(b, "item_id")))
            .then_with(|| crate::collation::compare(text(a, "kind"), text(b, "kind")))
            .then_with(|| crate::collation::compare(text(a, "event_title"), text(b, "event_title")))
            .then_with(|| {
                crate::collation::compare(
                    a["reminder_text"].as_str().unwrap_or("null"),
                    b["reminder_text"].as_str().unwrap_or("null"),
                )
            })
    });
    // Calendar applies its cap before context excludes terminal events.
    let rows: Vec<_> = rows
        .into_iter()
        .take(limit)
        .map(|(row, _)| row)
        .filter(|row| {
            !corpus.iter().any(|item| {
                item["id"] == row["item_id"] && lifecycle.terminal(text(item, "status"))
            })
        })
        .map(|row| {
            if !focus_ids.contains(text(&row, "item_id")) {
                return row;
            }
            let mut reference = json!({"at":row["at"],"date":row["date"],"kind":row["kind"],"item_id":row["item_id"],"reference_only":true});
            match text(&row, "kind") {
                "event" => {
                    reference["event_title"] = row["event_title"].clone();
                    reference["event_recurring"] = row["event_recurring"].clone();
                }
                "reminder" => reference["reminder_text"] = row["reminder_text"].clone(),
                _ => {}
            }
            reference
        })
        .collect();
    let ids: BTreeSet<_> = rows.iter().map(|row| text(row, "item_id")).collect();
    (
        json!({"events":rows.len(),"items":ids.len(),"deadlines":rows.iter().filter(|row|row["kind"]=="deadline").count(),"reminders":rows.iter().filter(|row|row["kind"]=="reminder").count(),"scheduled":rows.iter().filter(|row|row["kind"]=="event").count()}),
        rows,
    )
}
/// Refuses unsupported mutable ranking state instead of silently ignoring it.
fn context_state_boundary(
    workspace: &Workspace,
    corpus: &[Value],
    global: Option<std::path::PathBuf>,
) -> Result<(), PmRustError> {
    for root in global
        .into_iter()
        .chain(std::iter::once(workspace.pm_root().to_path_buf()))
    {
        for entry in std::fs::read_dir(root.join("extensions"))
            .into_iter()
            .flatten()
            .flatten()
        {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let Some(manifest) = extension_health::manifest_for_context(&entry.path())? else {
                continue;
            };
            if manifest["contributions"]["service_overrides"]
                .as_array()
                .is_some_and(|services| {
                    services
                        .iter()
                        .any(|service| service == "context_relevance")
                })
            {
                return Err(crate::collections::refusal(
                    "Native context does not execute declared context_relevance service overrides; use the published pm CLI.",
                    2,
                    json!({"code":"unsupported_native_context"}),
                ));
            }
        }
    }
    let runtime = workspace.pm_root().join("runtime");
    let load = |name: &str| {
        std::fs::read(runtime.join(name))
            .ok()
            .and_then(|bytes| crate::strict_json::from_slice::<Value>(&bytes).ok())
    };
    let snapshot = load("context-signals-context.json");
    // The published store keeps format 3 and moved its signal set to version 3; it rebuilds
    // a snapshot of any other version as invalid, which the native port refuses instead.
    let invalid = runtime.join("context-signals-context.json").is_file()
        && snapshot.as_ref().is_none_or(|snapshot| {
            snapshot["format_version"] != 3
                || snapshot["signal_set_version"] != 3
                || !snapshot["items"].is_array()
        });
    let stale = snapshot.as_ref().is_some_and(|snapshot| {
        let ids: BTreeSet<_> = snapshot["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| row["id"].as_str())
            .collect();
        let actual: BTreeSet<_> = corpus.iter().map(|item| text(item, "id")).collect();
        ids != actual
            || (snapshot["source"] == "derived_index"
                && load("metadata-cache-manifest.json")
                    .as_ref()
                    .is_some_and(|manifest| manifest["source_cursor"] != snapshot["source_cursor"]))
    });
    if invalid || stale {
        return Err(crate::collections::refusal(
            "Native brief context cannot certify invalid or stale derived ranking state; use the published pm CLI.",
            2,
            json!({"code":"unsupported_native_context"}),
        ));
    }
    Ok(())
}
/// Resolves the published global extension root without modifying agent environment state.
fn extension_health_global() -> Option<std::path::PathBuf> {
    std::env::var_os("PM_GLOBAL_PATH")
        .filter(|path| !path.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os(HOME_VARIABLE)
                .map(|home| std::path::PathBuf::from(home).join(".pm-cli"))
        })
}
/// Removes or folds identical tags across every emitted focus collection.
fn project_tags(result: &mut Value, omit: bool) {
    const GROUPS: [&str; 5] = [
        "high_level",
        "low_level",
        "blocked_fallback",
        "recently_created",
        "unparented",
    ];
    let tags: BTreeMap<String, String> = GROUPS
        .iter()
        .flat_map(|name| result[name].as_array().into_iter().flatten())
        .map(|row| {
            let mut tags: Vec<_> = row["tags"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            tags.sort_unstable();
            (text(row, "id").to_owned(), tags.join("\0"))
        })
        .collect();
    for name in GROUPS {
        for row in result
            .get_mut(name)
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            let parent = text(row, "parent").to_owned();
            if omit {
                row.as_object_mut().map(|row| row.shift_remove("tags"));
            } else if !parent.is_empty() && tags.get(&parent) == tags.get(text(row, "id")) {
                row.as_object_mut().map(|row| row.shift_remove("tags"));
                row["tags_inherited"] = json!(parent);
            }
        }
    }
}
/// Ranking and advisory counts computed from the same per-item history snapshot.
struct ContextHistory<'a> {
    ranks: BTreeMap<&'a str, usize>,
    unowned: usize,
    idle: usize,
}

/// Loads each relevant stream once while preserving the independent activity rules.
fn context_history<'a>(
    workspace: &Workspace,
    items: &'a [Value],
    lifecycle: &Lifecycle,
    settings: &Value,
    now: time::OffsetDateTime,
) -> Result<ContextHistory<'a>, PmRustError> {
    use crate::mutation::claim_activity;
    let threshold = claim_activity::context_threshold(settings);
    let now = claim_activity::epoch_millis(now);
    let mut recent = Vec::new();
    let mut unowned = 0;
    let mut idle = 0;
    for item in items {
        let id = text(item, "id");
        let status = text(item, "status");
        let advisory = lifecycle.context_progress(status);
        let history = if lifecycle.terminal(status) {
            if !advisory {
                continue;
            }
            context_records(workspace, id).unwrap_or_default()
        } else {
            let history = context_records(workspace, id)?;
            recent.push((id, recency_key(&recency(&history, item))));
            history
        };
        if !advisory {
            continue;
        }
        unowned +=
            usize::from(crate::history::trim_evidence_line(text(item, "assignee")).is_empty());
        let activity = std::iter::once(text(item, "updated_at"))
            .chain(history.iter().filter_map(claim_activity::activity))
            .filter_map(claim_activity::parse_stored_timestamp)
            .max();
        if let Some(activity) = activity
            && (now - activity) / 3_600_000 >= threshold
        {
            idle += 1;
        }
    }
    recent.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| crate::collation::compare(a.0, b.0))
    });
    let ranks = recent
        .into_iter()
        .enumerate()
        .map(|(index, (id, _))| (id, index))
        .collect();
    Ok(ContextHistory {
        ranks,
        unowned,
        idle,
    })
}

/// Preserve producer warnings and append faults from the captured item stream.
fn append_item_warnings(result: &mut Value, item_warnings: Vec<String>) {
    if !item_warnings.is_empty() {
        let mut warnings = result["warnings"].as_array().cloned().unwrap_or_default();
        warnings.extend(item_warnings.into_iter().map(Value::String));
        result["warnings"] = json!(warnings);
    }
}

impl Workspace {
    /// Renders ranked focus, selected context sections and the oracle's omission receipt.
    ///
    /// # Errors
    /// Returns invalid controls, unsupported runtime or settings contracts, and storage errors.
    pub fn context(&self, options: &ContextOptions, now: &str) -> Result<ListOutput, PmRustError> {
        self.context_with_global(options, now, extension_health_global())
    }

    /// Renders a CLI context request and accounts for an explicit `--format toon` alias.
    ///
    /// # Errors
    /// Returns context validation and storage errors.
    pub fn context_for_cli(
        &self,
        options: &ContextOptions,
        now: &str,
        explicit_toon: bool,
    ) -> Result<ListOutput, PmRustError> {
        self.context_with_encoding(options, now, extension_health_global(), explicit_toon)
    }

    /// Renders context using one captured global extension root for every boundary and diagnostic.
    pub(crate) fn context_with_global(
        &self,
        options: &ContextOptions,
        now: &str,
        global: Option<std::path::PathBuf>,
    ) -> Result<ListOutput, PmRustError> {
        self.context_with_encoding(options, now, global, false)
    }

    /// Applies context settings and diagnostic policy before preparing the response.
    fn context_with_encoding(
        &self,
        options: &ContextOptions,
        now: &str,
        global: Option<std::path::PathBuf>,
        explicit_toon: bool,
    ) -> Result<ListOutput, PmRustError> {
        let now_instant =
            time::OffsetDateTime::parse(now, &time::format_description::well_known::Rfc3339)
                .map_err(|_| {
                    crate::collections::refusal(
                        "Invalid time value",
                        1,
                        json!({"code":"unknown_error"}),
                    )
                })?;
        let read = crate::ownership::orientation_settings(self.pm_root())?;
        let mut settings = read.value;
        if read.unsupported_context {
            return Err(crate::collections::refusal(
                "Native context does not certify invalid context settings diagnostics; use the published pm CLI.",
                2,
                json!({"code":"unsupported_native_context","field":"settings.context","required":"Use object-valued context settings or the published pm CLI for schema-warning fallback."}),
            ));
        }
        let settings_fallback = read.fallback;
        sections::normalize_settings(&mut settings);
        self.context_with_settings(
            options,
            now,
            now_instant,
            global,
            settings,
            settings_fallback,
            explicit_toon,
        )
        .map_err(|error| error.with_settings_fallback(settings_fallback))
    }

    /// Reports the stored settings fallback warning for paths that refuse before execution.
    ///
    /// A parser refusal cannot run the settings-aware read pipeline, but the
    /// published CLI still reports the settings warning before refusing, so the
    /// same stored-context validation produces the warning here. A missing or
    /// unreadable tracker produces no warning: the runtime path owns that error.
    #[must_use]
    pub fn context_settings_warning(&self) -> Option<&'static str> {
        let read = crate::ownership::orientation_settings(self.pm_root()).ok()?;
        if read.unsupported_context {
            // The hard non-object refusal boundary matches the runtime path.
            return None;
        }
        read.fallback
            .then_some(crate::json_output::SETTINGS_FALLBACK_WARNING)
    }

    /// Evaluate one context request using the captured settings and warning policy.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn context_with_settings(
        &self,
        options: &ContextOptions,
        now: &str,
        now_instant: time::OffsetDateTime,
        global: Option<std::path::PathBuf>,
        mut settings: Value,
        settings_fallback: bool,
        explicit_toon: bool,
    ) -> Result<ListOutput, PmRustError> {
        let original = options;
        let mut prepared = options.clone();
        let intent = intent::prepare(self, &mut prepared, global.as_deref())?;
        let options = &prepared;
        let depth = trim_control(
            options
                .depth
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    settings["context"]["default_depth"]
                        .as_str()
                        .unwrap_or("brief")
                }),
        )
        .to_lowercase();
        if !["brief", "standard", "deep", "full"].contains(&depth.as_str()) {
            return Err(invalid(
                "Context --depth must be one of brief|standard|deep|full",
            ));
        }
        let limit = options
            .limit
            .as_ref()
            .map(|raw| {
                numeric(
                    raw,
                    true,
                    0,
                    "--limit must be a non-negative integer".to_owned(),
                )
            })
            .transpose()?
            .unwrap_or(if depth == "full" {
                9_007_199_254_740_991
            } else {
                10
            });
        let mut names = sections::selected(&depth, &settings);
        if !options.sections.is_empty() {
            names.clear();
            for requested in &options.sections {
                let normalized = trim_control(requested).to_lowercase();
                let Some(name) = sections::NAMES.iter().find(|name| **name == normalized) else {
                    let domain = sections::selected("full", &settings);
                    return Err(crate::collections::refusal(
                        format!("Context --section must be one of {}", domain.join("|")),
                        2,
                        json!({"code":"invalid_argument_value","next_steps":[format!("Allowed values: {}",domain.join("|")),"Run \"pm context --help\" to confirm command-specific constraints."],"examples":["pm context --section hierarchy","pm context --help"],"recovery":{"allowed_values":domain}}),
                    ));
                };
                if !names.contains(name) {
                    names.push(*name);
                }
            }
        }
        if let Some(raw) = options
            .activity_limit
            .as_deref()
            .filter(|raw| !raw.is_empty())
        {
            if trim_control(raw).is_empty() {
                return Err(invalid("--activity-limit must be a non-negative integer"));
            }
            let value = numeric(
                raw,
                true,
                0,
                "--activity-limit must be a non-negative integer".to_owned(),
            )?;
            settings["context"]["activity_limit"] = json!(value);
        }
        let budget = if let Some(intent) = &intent {
            intent.budget
        } else {
            token_budget(options.token_budget.as_deref())?
                .unwrap_or_else(|| limit.saturating_mul(160).max(256))
        };
        let mut documents = Vec::new();
        let mut item_warnings = Vec::new();
        for document in self.stream_items(if names.is_empty() {
            crate::read_projection::Projection::Context
        } else {
            crate::read_projection::Projection::ContextSections
        })? {
            match document {
                Ok(document) => documents.push(document),
                Err(
                    PmRustError::InvalidItemDocument { path, .. } | PmRustError::Io { path, .. },
                ) => {
                    item_warnings.push(format!(
                        "item_list_item_read_failed:{}",
                        path.strip_prefix(self.pm_root())
                            .unwrap_or(&path)
                            .to_string_lossy()
                            .replace('\\', "/")
                    ));
                }
                Err(error) => return Err(error),
            }
        }
        // The published reader reports unreadable items in localized path order.
        item_warnings.sort_by(|a, b| crate::collation::compare(a, b));
        #[cfg(test)]
        crate::lifecycle_admission::before_path_read(self.pm_root());
        let lifecycle = if settings_fallback {
            Lifecycle::load_from_settings(self.pm_root(), &Value::Null)?
        } else {
            Lifecycle::load(self.pm_root())?
        };
        let blocked = crate::selection::dependency_blocked_ids(&documents, &lifecycle);
        // Keep the list's default source order while projecting this one captured corpus.
        documents.sort_by_cached_key(|document| {
            let metadata = &document.metadata;
            (
                lifecycle.terminal(&metadata.status),
                metadata.priority,
                std::cmp::Reverse(crate::list::timestamp_key(&metadata.updated_at)),
                metadata.id.clone(),
            )
        });
        let corpus: Vec<_> = documents
            .into_iter()
            .map(|document| {
                let mut value = serde_json::to_value(document.metadata).unwrap_or_default();
                crate::json_output::normalize_read_numbers(&mut value);
                value
            })
            .collect();
        if corpus.len() >= 10000 {
            return Err(crate::collections::refusal(
                "Native brief context does not yet support workspace-memory rollups at 10000 items; use the published pm CLI.",
                2,
                json!({"code":"unsupported_native_context"}),
            ));
        }
        let mut items: Vec<_> = corpus
            .iter()
            .filter(|item| !lifecycle.terminal(text(item, "status")))
            .cloned()
            .collect();
        let mut keyed: Vec<_> = items
            .drain(..)
            .map(|item| {
                let absent = item["deadline"].is_null();
                let deadline = (!absent).then(|| deadline_key(&item));
                let updated = crate::list::timestamp_key(text(&item, "updated_at"));
                (item, (absent, deadline), updated)
            })
            .collect();
        keyed.sort_by(|(a, a_deadline, a_updated), (b, b_deadline, b_updated)| {
            status_rank(a, &lifecycle)
                .cmp(&status_rank(b, &lifecycle))
                .then_with(|| optional(&a["priority"], &b["priority"], false))
                .then_with(|| optional(&a["order"], &b["order"], false))
                .then_with(|| a_deadline.cmp(b_deadline))
                .then_with(|| b_updated.cmp(a_updated))
                .then_with(|| crate::collation::compare(text(a, "id"), text(b, "id")))
        });
        items = keyed.into_iter().map(|(item, _, _)| item).collect();
        let env = std::env::vars_os()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
            .collect();
        let identity =
            crate::AuthorIdentity::resolve(None, settings["author_default"].as_str(), &env);
        context_state_boundary(self, &items, global.clone())?;
        let affinity = affinity(self, &identity, now);
        let history = context_history(self, &corpus, &lifecycle, &settings, now_instant)?;
        let ranking = ranked(
            &history.ranks,
            &items,
            now,
            &lifecycle,
            &identity.author,
            &affinity,
        );
        let active: Vec<_> = ranking
            .iter()
            .filter(|(item, _)| lifecycle.role(text(item, "status"), "active"))
            .collect();
        let bounded = options.limit.is_some() || options.after.is_some() || corpus.len() >= 10000;
        let mut semantic =
            json!({"extensionHealth":!options.no_extension_health,"tags":!options.no_tags});
        if let Some(depth) = &options.depth {
            semantic["depth"] = json!(depth);
        }
        if let Some(budget) = &options.token_budget {
            semantic["tokenBudget"] = json!(budget);
        }
        if let Some(intent) = &options.intent {
            semantic["for"] = json!(intent);
        }
        let contract = json!({"pmRoot":crate::pagination::query_root(&self.query_pm_root().to_string_lossy()),"options":semantic});
        let hash = crate::history::sha256_digest(
            format!("context\0{}", crate::pagination::stable(&contract)).as_bytes(),
        );
        let fingerprint = &hash[..24];
        let start = if let Some(raw) = &options.after {
            let cursor = crate::pagination::query(raw, fingerprint)?;
            if let Some(index) = active
                .iter()
                .position(|(item, _)| item["id"] == cursor["after_id"])
            {
                index + 1
            } else if let Some(index) = cursor["after_index"].as_u64() {
                usize::try_from(index)
                    .unwrap_or(usize::MAX)
                    .min(active.len())
            } else {
                return Err(crate::pagination::refusal(
                    "invalid_query_cursor",
                    format!(
                        "Query cursor item {} is no longer present in this result set.",
                        text(&cursor, "after_id")
                    ),
                ));
            }
        } else {
            0
        };
        let page: Vec<_> = active
            .iter()
            .skip(start)
            .take(if bounded { limit } else { usize::MAX })
            .copied()
            .collect();
        let packing_ids: BTreeSet<_> = page
            .iter()
            .map(|(item, _)| text(item, "id"))
            .chain(
                ranking
                    .iter()
                    .filter(|(item, _)| {
                        blocked.contains(text(item, "id"))
                            && !lifecycle.role(text(item, "status"), "active")
                    })
                    .take(limit)
                    .map(|(item, _)| text(item, "id")),
            )
            .collect();
        let packed = pack(
            &ranking
                .iter()
                .filter(|(item, _)| packing_ids.contains(text(item, "id")))
                .cloned()
                .collect::<Vec<_>>(),
            budget,
            &affinity
                .claims
                .iter()
                .filter(|(_, value)| **value >= 1.0)
                .map(|(id, _)| id.clone())
                .collect(),
        );
        let packed_active: Vec<_> = packed
            .iter()
            .filter(|item| lifecycle.role(text(item, "status"), "active"))
            .collect();
        let packed_blocked: Vec<_> = packed
            .iter()
            .filter(|item| blocked.contains(text(item, "id")))
            .collect();
        let high_ids: BTreeSet<_> = packed_active
            .iter()
            .filter(|item| {
                matches!(
                    text(item, "type"),
                    "Epic" | "Feature" | "Decision" | "Milestone"
                ) || container(text(item, "id"), &corpus, &lifecycle)
            })
            .map(|item| text(item, "id"))
            .collect();
        let mut high: Vec<_> = packed_active
            .iter()
            .filter(|item| high_ids.contains(text(item, "id")))
            .take(limit)
            .map(|item| focus(item, &corpus, &blocked, &lifecycle))
            .collect();
        let mut low: Vec<_> = packed_active
            .iter()
            .filter(|item| !high_ids.contains(text(item, "id")))
            .take(limit)
            .map(|item| focus(item, &corpus, &blocked, &lifecycle))
            .collect();
        let mut fallback: Vec<_> = if active.is_empty() {
            packed_blocked
                .iter()
                .take(limit)
                .map(|item| focus(item, &corpus, &blocked, &lifecycle))
                .collect()
        } else {
            vec![]
        };
        if names.iter().any(|name| {
            matches!(
                *name,
                "hierarchy"
                    | "progress"
                    | "blockers"
                    | "staleness"
                    | "recently_created"
                    | "unparented"
            )
        }) {
            let tree = sections::Hierarchy::new(&corpus, true);
            for row in high.iter_mut().chain(&mut low).chain(&mut fallback) {
                tree.enrich(row, &lifecycle);
            }
        }
        let focus_ids = high
            .iter()
            .chain(&low)
            .chain(&fallback)
            .map(|item| text(item, "id").to_owned())
            .collect();
        let (agenda_summary, events) = agenda(&corpus, &focus_ids, now, limit, &lifecycle);
        let in_progress = high
            .iter()
            .chain(&low)
            .chain(&fallback)
            .filter(|item| lifecycle.context_progress(text(item, "status")))
            .count();
        let all_active = corpus
            .iter()
            .filter(|item| lifecycle.role(text(item, "status"), "active"))
            .count();
        let all_progress = corpus
            .iter()
            .filter(|item| lifecycle.context_progress(text(item, "status")))
            .count();
        let mut summary: serde_json::Map<String, Value> = [
            ("returned_focus", json!({"active_items":high.len()+low.len()+fallback.len(),"in_progress":in_progress,"open":high.len()+low.len()+fallback.len()-in_progress,"blocked":high.iter().chain(&low).chain(&fallback).filter(|row|row["blocked"]==true).count()})),
            ("blocked_fallback_used", json!(active.is_empty())),
            ("high_level", json!(high.len())),
            ("low_level", json!(low.len())),
            ("agenda_events", json!(events.len())),
            ("scope", json!("matching_items")),
            ("active_items", json!(all_active)),
            ("open", json!(corpus.iter().filter(|item| lifecycle.role(text(item, "status"), "active") && !lifecycle.context_progress(text(item, "status"))).count())),
            ("in_progress", json!(all_progress)),
        ].into_iter().map(|(key, value)| (key.to_owned(), value)).collect();
        for (field, count) in [
            ("in_progress_unowned", history.unowned),
            ("in_progress_idle", history.idle),
        ] {
            if count > 0 {
                summary.insert(field.to_owned(), json!(count));
            }
        }
        summary.extend([
            ("blocked".to_owned(), json!(blocked.len())),
            ("total_items".to_owned(), json!(corpus.len())),
            (
                "closed".to_owned(),
                json!(
                    corpus
                        .iter()
                        .filter(|item| lifecycle.canonical(text(item, "status"))
                            == lifecycle.canonical("closed"))
                        .count()
                ),
            ),
            (
                "canceled".to_owned(),
                json!(
                    corpus
                        .iter()
                        .filter(|item| lifecycle.canonical(text(item, "status"))
                            == lifecycle.canonical("canceled"))
                        .count()
                ),
            ),
        ]);
        let mut result = json!({"output_default":"toon","now":now,"depth":depth,"sections_included":names,"window":{"anchor":now,"start":now,"end":null,"past":false,"from":null,"to":null},"filters":{"type":null,"tag":null,"priority":null,"assignee":null,"assignee_filter":null,"sprint":null,"release":null,"limit":options.limit,"parent":null,"token_budget":number(budget),"runtime_filters":{}},"summary":summary,"high_level":high,"low_level":low,"blocked_fallback":fallback,"agenda":{"summary":agenda_summary,"events":events}});
        let mut row_states = json!({});
        let mut needs_states = false;
        for name in ["high_level", "low_level", "blocked_fallback"] {
            let states: String = result[name]
                .as_array()
                .into_iter()
                .flatten()
                .map(|row| {
                    let progress = lifecycle.context_progress(text(row, "status"));
                    needs_states |= progress != (row["status"] == "in_progress");
                    match (progress, row["blocked"] == true) {
                        (true, true) => 'I',
                        (true, false) => 'i',
                        (false, true) => 'O',
                        (false, false) => 'o',
                    }
                })
                .collect();
            row_states[name] = json!(states);
        }
        if needs_states {
            result["summary"]["focus_row_states"] = row_states;
        }
        if bounded {
            result["applied_limit"] = json!(limit);
            if !page.is_empty() && start + page.len() < active.len() {
                result["has_more"] = json!(true);
                result["truncated"] = json!(true);
                result["next_cursor"] = json!(crate::pagination::after(
                    fingerprint,
                    &page[page.len() - 1].0,
                    start + page.len() - 1
                ));
            }
        }
        if !options.no_extension_health
            && let Some(health) = extension_health(self, &settings, global, now_instant)?
        {
            result["extension_health"] = health;
        }
        let extras = if names.is_empty() {
            json!({})
        } else {
            sections::build(
                self,
                &names,
                &corpus,
                &packed_active,
                &packed_blocked,
                &blocked,
                &lifecycle,
                now,
                limit,
                &settings,
            )?
        };
        // Attach in the published field order, independent of section selection order.
        for name in sections::NAMES {
            if let Some(value) = extras.get(name) {
                result[name] = value.clone();
            }
        }
        project_tags(&mut result, options.no_tags);
        if intent.is_none() {
            append_item_warnings(&mut result, std::mem::take(&mut item_warnings));
        }
        if packed_active.is_empty() && packed_blocked.is_empty() && events.is_empty() {
            result["suggestions"] = json!([
                "pm create --type Task --title \"...\" to add a new work item",
                "pm list --status closed --limit 5 to review recent completions",
                "pm search <keywords> to find related past work",
                "pm aggregate for a full project status overview"
            ]);
        }
        let groups: Vec<_> = sections::NAMES
            .iter()
            .filter(|name| !names.contains(name))
            .map(|name| json!({"name":name,"restore_with":format!("--section {name}")}))
            .collect();
        result["omission_receipt"] = json!({"has_omissions":!groups.is_empty(),"omitted_field_group_count":groups.len(),"omitted_field_groups":groups,"summary_scope":"matching_items"});
        if let Some(intent) = &intent {
            result = intent.attach(result.into(), original, item_warnings).value;
        }
        if options.after.is_some() && result["context_intent"]["result_omitted"] != true {
            crate::pagination::project_continuation(&mut result, fingerprint);
        }
        // Ordinary context retains the published decimal-only output ceiling alias.
        let explicit_budget = original
            .token_budget
            .as_deref()
            .filter(|raw| intent.is_some() || trim_control(raw).bytes().all(|b| b.is_ascii_digit()))
            .map(|_| budget);
        crate::read_output::apply_orientation_with_encoding(
            result.into(),
            &crate::ListOptions {
                limit: original.limit.clone(),
                token_budget: original.token_budget.clone(),
                brief: !original.sections.is_empty(),
                toon: options.toon,
                ..Default::default()
            },
            "context",
            &["high_level", "low_level"],
            explicit_budget,
            crate::read_output::OrientationEncoding {
                format: explicit_toon,
                output_format: false,
            },
        )
        .map(|mut result| {
            result.settings_warning = settings_fallback;
            if result.get("context_intent").is_some() && result.get("read_output").is_some() {
                crate::read_output::stabilize_orientation(&mut result, options.toon);
            }
            result
        })
    }
}

/// Validates the explicit token ceiling shared by context collection and intent preparation.
fn token_budget(raw: Option<&str>) -> Result<Option<usize>, PmRustError> {
    raw.map(|raw| {
        numeric(
            raw,
            true,
            1,
            "--token-budget must be a positive integer".to_owned(),
        )
    })
    .transpose()
}

#[cfg(test)]
#[path = "../tests/support/orientation_context_unit.rs"]
pub(crate) mod tests;
