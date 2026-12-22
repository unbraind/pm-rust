//! Single-item revision checks for native updates.

use super::{ItemDocument, OrderedDocument, Path, PmRustError, history};
use crate::collections::refusal;
use crate::orientation::trim_control;
use serde_json::{Value, json};

/// Match the published usage error without echoing credential fragments.
fn invalid(value: &str, reason: &str) -> PmRustError {
    refusal(
        format!("Invalid expected revision {}: {reason}.", json!(value)),
        2,
        json!({
            "code":"expect_hash_invalid", "value":value,
            "required":"Pass the 64-character item_hash from pm get <id> --json, optionally as <id>=<item_hash>.",
            "why":"Validation protects data consistency and deterministic behavior across commands.",
            "next_steps":["Check allowed values in command help, then rerun with corrected input."],
            "examples":["--expect-hash <item_hash>", "--expect-hash pm-a1b2=<item_hash>"]
        }),
    )
}

/// Resolve bare or item-qualified hashes to the single update target.
pub(super) fn parse(id: &str, raw: &str, prefix: &str) -> Result<String, PmRustError> {
    let mut expected = None;
    for spec in raw.split(',').map(trim_control).filter(|s| !s.is_empty()) {
        let hash = if let Some((target, hash)) = spec.rsplit_once('=') {
            let target = trim_control(target);
            if target.is_empty() {
                return Err(invalid(spec, "the item id before = is empty"));
            }
            if target != id && id.strip_prefix(prefix) != Some(target) {
                return Err(invalid(
                    spec,
                    "the item id does not match the update target",
                ));
            }
            hash
        } else {
            spec
        };
        let normalized = trim_control(hash).to_ascii_lowercase();
        if normalized.len() != 64 || !normalized.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(invalid(
                hash,
                "the revision is not a 64-character hexadecimal item_hash",
            ));
        }
        if expected.as_ref().is_some_and(|prior| prior != &normalized) {
            return Err(refusal(
                format!("Item {id} has two different expected revisions."),
                2,
                json!({"code":"expected_revision_duplicate","required":"Declare at most one expected revision per item."}),
            ));
        }
        expected = Some(normalized);
    }
    expected.ok_or_else(|| invalid(raw, "the value is empty"))
}

/// Map a history pointer to its public field, regardless of nested array or object edits.
pub(super) fn patch_field(pointer: &str) -> Option<&str> {
    let path = pointer.strip_prefix('/')?;
    path.strip_prefix("metadata/")
        .unwrap_or(path)
        .split('/')
        .next()
}

/// Include the last ten changes following the most recent occurrence of the hash.
fn changes_since(entries: &[Value], expected: &str) -> Value {
    let start = entries.iter().enumerate().rev().find_map(|(index, entry)| {
        if entry["after_hash"] == expected {
            Some(index + 1)
        } else {
            (entry["before_hash"] == expected).then_some(index)
        }
    });
    let changes = start.map_or(&[][..], |index| &entries[index..]);
    let omitted = changes.len().saturating_sub(10);
    let rows: Vec<_> = changes[omitted..]
        .iter()
        .map(|entry| {
            let mut fields: Vec<_> = entry["patch"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|patch| patch_field(patch["path"].as_str()?))
                .collect();
            fields.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            fields.dedup();
            json!({"ts":entry["ts"],"op":entry["op"],"author":entry["author"],"fields":fields})
        })
        .collect();
    json!({"expected_revision_recorded":start.is_some(),"changes_since":rows,"changes_since_omitted":omitted})
}

/// Only journal recovery can advance the document between the two locked checks.
#[derive(Clone, Copy)]
pub(super) enum Phase {
    BeforeRecovery,
    AfterRecovery,
}

/// Compare a locked document, enriching conflicts only when its history is readable.
pub(super) fn check(
    root: &Path,
    document: &ItemDocument,
    expected: &str,
    phase: Phase,
) -> Result<(), PmRustError> {
    let current = history::document_hash(&OrderedDocument::from_document(document));
    if current == expected {
        return Ok(());
    }
    let id = &document.metadata.id;
    let mut context = json!({
        "code":"item_revision_conflict", "item_id":id, "reason":"revision_changed",
        "expected_revision":expected, "current_revision":current,
        "why":"The caller declared the revision its decision was based on, and another write changed the item before this locked write."
    });
    // The CLI has the original path spelling, which may differ from this resolved root.
    let scope = if crate::refusal::cli_projects_refusals() {
        None
    } else {
        crate::command_line::exact_tracker_args(root)
    };
    crate::refusal::revision_guidance(&mut context, scope.as_deref(), true);
    if let Ok(entries) = crate::orientation::records_at(root, id) {
        context["details"] = changes_since(&entries, expected);
    }
    let outcome = match phase {
        Phase::BeforeRecovery => "Nothing was written to this item.",
        Phase::AfterRecovery => {
            "Recovery completed an earlier write to this item. The requested update was not applied."
        }
    };
    Err(refusal(
        format!(
            "Item {id} is no longer at the expected revision {}; refusing to write over a revision this decision did not see. {outcome}",
            &expected[..12]
        ),
        4,
        context,
    ))
}
