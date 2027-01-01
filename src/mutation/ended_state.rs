//! What a return to active work clears from an ended item, and what it brings back
//! of the state the history records from before the item ended.

use super::{ItemDocument, duplicate_mark::MARK, ownership_text};
use crate::list_registry::Lifecycle;
use serde_json::Value;

/// Closure evidence in the order the published receipt names it.
const EVIDENCE: [&str; 8] = [
    "closed_at",
    "completed_at",
    "close_reason",
    "resolution",
    "expected_result",
    "actual_result",
    "fixed_version",
    MARK,
];
/// Evidence that describes the defect or the plan while work is active.
const RESULTS: [&str; 2] = ["expected_result", "actual_result"];
/// Metadata that the last active state is read from.
const FOLLOWED: [&str; 4] = ["status", "plan_mode", RESULTS[0], RESULTS[1]];
/// Plan modes that allow further changes to a plan.
const OPEN_PLAN_MODES: [&str; 6] = [
    "draft",
    "research",
    "review",
    "approved",
    "executing",
    "paused",
];
/// Plan modes that end a plan.
const FINAL_PLAN_MODES: [&str; 2] = ["completed", "superseded"];

/// What an item held in its last active state.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct StateBeforeEnd {
    /// The expected and the actual result, each only where the item held one.
    results: Vec<(&'static str, Value)>,
    /// How far a plan was.
    plan_mode: Option<String>,
}

/// An item as it was before its return to active work, and what the history gave back.
pub(super) struct Return {
    before: serde_json::Map<String, Value>,
    results: Vec<(&'static str, Value)>,
}

/// The effects of a return to active work.
pub(super) struct Returned {
    /// How many metadata fields changed.
    pub(super) changed: usize,
    /// What was cleared and what came back, as the published receipt says it.
    pub(super) warnings: Vec<String>,
}

/// Sets the followed fields from a complete metadata object.
fn assign(held: &mut [Option<Value>; 4], metadata: Option<&Value>) {
    for (slot, field) in held.iter_mut().zip(FOLLOWED) {
        *slot = metadata.and_then(|metadata| metadata.get(field)).cloned();
    }
}

/// Applies one recorded patch row to the followed fields; other rows do not matter.
fn follow(held: &mut [Option<Value>; 4], row: &Value) {
    let (Some(op), Some(path)) = (row["op"].as_str(), row["path"].as_str()) else {
        return;
    };
    let stored = row.get("value").filter(|_| op != "remove");
    let path = crate::orientation::history_pointer(path);
    if path.is_empty() {
        assign(held, stored.and_then(|document| document.get("metadata")));
    } else if path == "/metadata" {
        assign(held, stored);
    } else if let Some(index) = FOLLOWED
        .iter()
        .position(|field| path.strip_prefix("/metadata/") == Some(*field))
    {
        held[index] = stored.cloned();
    }
}

/// The last active state of an item by its history, or `None` where it records none.
pub(super) fn before_end(history: &[Value], lifecycle: &Lifecycle) -> Option<StateBeforeEnd> {
    let mut held = [None, None, None, None];
    let mut last: Option<StateBeforeEnd> = None;
    let mut deleted = false;
    for entry in history {
        for row in entry["patch"].as_array().into_iter().flatten() {
            follow(&mut held, row);
        }
        let [status, plan_mode, expected, actual] = &held;
        let Some(status) = status else {
            deleted = true;
            continue;
        };
        // What a create stores after a deletion is another item; a restored one goes on.
        if deleted && entry["op"] != "restore" {
            last = None;
        }
        deleted = false;
        let plan_mode = plan_mode
            .as_ref()
            .and_then(Value::as_str)
            .filter(|mode| OPEN_PLAN_MODES.contains(mode) || FINAL_PLAN_MODES.contains(mode))
            .map(str::to_owned);
        let status = status.as_str().unwrap_or_default();
        if !lifecycle.known(status) {
            // A status the tracker no longer has does not say whether the item was active,
            // and an approval from before such a change may be withdrawn.
            if let Some(last) = last.as_mut().filter(|last| last.plan_mode != plan_mode) {
                last.plan_mode = None;
            }
        } else if !lifecycle.terminal(status) {
            let results = RESULTS
                .into_iter()
                .zip([expected, actual])
                .filter_map(|(key, value)| value.clone().map(|value| (key, value)))
                .filter(|(_, value)| {
                    value
                        .as_str()
                        .is_some_and(|text| !crate::orientation::trim_control(text).is_empty())
                })
                .collect();
            last = Some(StateBeforeEnd { results, plan_mode });
        }
    }
    last
}

/// Whether a stored evidence value survives the item store, which drops blank texts.
fn holds(value: Option<&Value>) -> bool {
    value.is_some_and(|value| match value {
        Value::String(text) => !crate::orientation::trim_control(text).is_empty(),
        _ => !value.is_null(),
    })
}

/// Removes the closure evidence and brings back the results and the plan mode of the last active state.
pub(super) fn return_to_work(
    document: &mut ItemDocument,
    earlier: Option<StateBeforeEnd>,
) -> Return {
    let StateBeforeEnd { results, plan_mode } = earlier.unwrap_or_default();
    let plan = document
        .metadata
        .item_type
        .trim()
        .eq_ignore_ascii_case("plan");
    // A schema field can store something else than a mark under its key.
    let marked = !ownership_text(document, MARK).trim().is_empty();
    let metadata = &mut document.metadata.extra;
    let before = metadata.clone();
    for key in EVIDENCE {
        if key != MARK || marked {
            metadata.remove(key);
        }
    }
    for (key, value) in &results {
        metadata.insert((*key).to_owned(), value.clone());
    }
    if plan
        && metadata
            .get("plan_mode")
            .and_then(Value::as_str)
            .is_some_and(|mode| FINAL_PLAN_MODES.contains(&mode))
    {
        let mode = plan_mode
            .filter(|mode| OPEN_PLAN_MODES.contains(&mode.as_str()))
            .unwrap_or_else(|| "draft".to_owned());
        metadata.insert("plan_mode".to_owned(), Value::String(mode));
    }
    Return { before, results }
}

impl Return {
    /// Compares the item as it will be stored with the one that had ended. A result that the
    /// same write names is an edit of its own and was not brought back.
    pub(super) fn report(&self, document: &ItemDocument) -> Returned {
        let id = &document.metadata.id;
        let after = &document.metadata.extra;
        let restored = self
            .results
            .iter()
            .filter(|(key, value)| {
                after.get(*key) == Some(value) && self.before.get(*key) != Some(value)
            })
            .map(|(key, _)| *key)
            .collect::<Vec<_>>();
        let cleared = EVIDENCE
            .into_iter()
            .filter(|key| {
                holds(self.before.get(*key)) && (!holds(after.get(*key)) || restored.contains(key))
            })
            .collect::<Vec<_>>();
        let changed = EVIDENCE
            .into_iter()
            .chain(["plan_mode"])
            .filter(|key| self.before.get(*key) != after.get(*key))
            .count();
        let mut warnings = Vec::new();
        if !cleared.is_empty() {
            warnings.push(format!(
                "terminal_evidence_cleared:{id}:{}:pm item reopen {id} \"<reason>\" keeps the closure as recurrence evidence",
                cleared.join(",")
            ));
        }
        if !restored.is_empty() {
            warnings.push(format!(
                "earlier_results_restored:{id}:{}:the item holds again what its history records before it ended",
                restored.join(",")
            ));
        }
        Returned { changed, warnings }
    }
}

/// Keeps the completion time in step with a move between statuses (GH-1931). Work that gets
/// done has the time of the move, and work that turns out not to be done loses its time. A
/// repeated status, or a move from done to done, changes nothing.
pub(super) fn settle_completion(
    document: &mut ItemDocument,
    from: &str,
    lifecycle: &Lifecycle,
    timestamp: &str,
) {
    let status = document.metadata.status.as_str();
    let done = |status| lifecycle.closes(status) || lifecycle.role(status, "terminal_done");
    if done(status) {
        if !done(from) {
            document
                .metadata
                .extra
                .insert("completed_at".to_owned(), timestamp.into());
        }
    } else if lifecycle.canonical(status) != lifecycle.canonical(from) {
        document.metadata.extra.remove("completed_at");
    }
}

#[cfg(test)]
#[path = "../../tests/support/ended_state_unit.rs"]
mod tests;
