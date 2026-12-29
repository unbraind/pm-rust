//! Read-only admission of the published ranking cache.

use super::{calendar_instant, calendar_timestamp, rankable_timestamp};
use crate::history::{sha256_digest, trim_evidence_line};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use std::{collections::BTreeMap, fs, io::ErrorKind, path::Path};

/// Persisted signal names and their positions in the native scoring model.
const SIGNALS: [(&str, usize); 6] = [
    ("recency", 1),
    ("activity_density", 2),
    ("graph_proximity", 3),
    ("priority_pressure", 5),
    ("risk_pressure", 6),
    ("knowledge_density", 8),
];

/// A cached row with its normalized recency coordinate and stored signal values.
pub(super) struct CachedItem {
    /// The absolute recency coordinate in epoch milliseconds.
    pub(super) recency: i128,
    /// Stored signal values in scoring model order.
    signals: [Option<f64>; SIGNALS.len()],
}

/// Validated cached rows keyed by item ID.
pub(super) type Rows = BTreeMap<String, CachedItem>;

/// The published warning for a snapshot that could not be admitted.
pub(super) const INVALID: &str = "context_signal_store_invalid";

/// The fields that the published store validates before considering freshness.
#[derive(Deserialize)]
struct Snapshot {
    format_version: f64,
    signal_set_version: f64,
    source_cursor: String,
    recency_evidence_fingerprint: String,
    generated_at: String,
    source: String,
    items: Vec<Row>,
}

/// An item row with raw numbers so the signals round as JavaScript numbers do.
#[derive(Deserialize)]
struct Row {
    id: String,
    signals: BTreeMap<String, Box<RawValue>>,
    signal_provenance: Value,
}

/// Reconstructs one normalized fingerprint entry from cached provenance.
fn recency_entry(row: &Row) -> Option<(Value, i128)> {
    let recency = &row.signal_provenance["recency"];
    let source = recency["source"].as_str()?;
    let coordinate = trim_evidence_line(recency["coordinate"].as_str()?);
    let history_op = recency.get("history_op");
    let event_class = recency.get("event_class");
    match source {
        "substantive_history"
            if history_op.is_none_or(Value::is_string)
                && event_class.is_none_or(|value| value == "substantive") => {}
        "release_cohort" | "created_at" => {
            if history_op.is_some() || event_class.is_some() {
                return None;
            }
        }
        _ => return None,
    }
    let coordinate = if coordinate.len() == 10 {
        format!("{coordinate}T00:00:00.000Z")
    } else {
        coordinate.to_owned()
    };
    if !rankable_timestamp(&coordinate) {
        return None;
    }
    let instant = calendar_instant(&coordinate)?;
    let coordinate = calendar_timestamp(instant);
    let millis = crate::mutation::claim_activity::epoch_millis(instant);
    Some((
        json!([row.id, source, coordinate, history_op, event_class]),
        i128::from(millis),
    ))
}

/// Validates exact protocol versions and all snapshot fields used for ranking.
#[allow(clippy::float_cmp)]
fn validated_rows(snapshot: &mut Snapshot) -> Option<Rows> {
    if snapshot.format_version != 3.0
        || snapshot.signal_set_version != 3.0
        || trim_evidence_line(&snapshot.source_cursor).is_empty()
        || crate::mutation::claim_activity::parse_stored_timestamp(&snapshot.generated_at).is_none()
        || !matches!(snapshot.source.as_str(), "derived_index" | "scan_fallback")
    {
        return None;
    }
    snapshot
        .items
        .sort_by(|a, b| crate::collation::compare(&a.id, &b.id));
    let mut evidence = String::new();
    let mut rows = BTreeMap::new();
    for row in &snapshot.items {
        let (entry, recency) = recency_entry(row)?;
        evidence.push_str(&crate::stringify_json(&entry, false));
        let mut signals = [None; SIGNALS.len()];
        for (name, value) in &row.signals {
            let index = SIGNALS.iter().position(|(key, _)| key == name)?;
            let value = value.get().parse::<f64>().ok()?;
            if !(0.0..=1.0).contains(&value) {
                return None;
            }
            signals[index] = Some(value);
        }
        if trim_evidence_line(&row.id).is_empty()
            || rows
                .insert(row.id.clone(), CachedItem { recency, signals })
                .is_some()
        {
            return None;
        }
    }
    (snapshot.recency_evidence_fingerprint
        == format!("sha256:{}", sha256_digest(evidence.as_bytes())))
    .then_some(rows)
}

/// Reproduces the published scan cursor from the authoritative candidate items.
fn scan_cursor(items: &[Value]) -> String {
    let mut sorted: Vec<_> = items.iter().collect();
    sorted.sort_by(|a, b| crate::collation::compare(super::text(a, "id"), super::text(b, "id")));
    let mut evidence = String::new();
    for item in sorted {
        let mut deps: Vec<_> = item["dependencies"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|dep| dep["id"].as_str())
            .collect();
        deps.sort_unstable_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        evidence.push_str(&crate::stringify_json(
            &json!([
                item["id"],
                item["updated_at"],
                item["status"],
                item["parent"],
                item["priority"],
                item["risk"],
                deps,
                super::count(item, "comments"),
                super::count(item, "notes"),
                super::count(item, "learnings"),
                super::count(item, "test_runs")
            ]),
            false,
        ));
    }
    format!("scan:{}", sha256_digest(evidence.as_bytes()))
}

/// Ignores missing or provably stale caches and flags unreadable or invalid data.
pub(super) fn read(runtime: &Path, items: &[Value]) -> Result<Option<Rows>, ()> {
    let bytes = match fs::read(runtime.join("context-signals-context.json")) {
        Ok(bytes) => bytes,
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(None);
        }
        Err(_) => return Err(()),
    };
    let Some(mut snapshot) =
        serde_json::from_str::<Option<Snapshot>>(&String::from_utf8_lossy(&bytes))
            .map_err(|_| ())?
    else {
        return Ok(None);
    };
    let rows = validated_rows(&mut snapshot).ok_or(())?;
    if rows.len() != items.len()
        || !items
            .iter()
            .all(|item| rows.contains_key(super::text(item, "id")))
        || (snapshot.source == "scan_fallback" && snapshot.source_cursor != scan_cursor(items))
    {
        return Ok(None);
    }
    Ok(Some(rows))
}

impl CachedItem {
    /// Tests whether a cache could alter scores before its freshness is certified.
    #[allow(clippy::float_cmp)]
    pub(super) fn changes_score(&self, scores: &[(f64, f64)]) -> bool {
        SIGNALS
            .iter()
            .zip(self.signals)
            .any(|((_, index), value)| value.is_some_and(|value| value != scores[*index].0))
    }
}
