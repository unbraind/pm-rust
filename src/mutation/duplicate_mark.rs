//! The `duplicate_of` mark belongs to the closure that set it: a later closure for
//! another reason leaves it behind, together with what pm wrote for it.

use super::{ItemDocument, Path, PmRustError, ownership_text};
use serde_json::Value;
use std::collections::BTreeMap;

/// The metadata key that stores the mark.
pub(super) const MARK: &str = "duplicate_of";

/// What the schema fields of a tracker say about the mark.
pub(super) struct MarkSchema {
    /// A schema field stores the mark, so active items hold one on purpose.
    pub(super) stored_by_field: bool,
    /// `pm update <id> --unset duplicate-of` removes the mark.
    pub(super) clearable: bool,
}

/// Spells a command-line name as the metadata key it stands for.
fn flag_key(name: &str) -> String {
    crate::list_registry::token(name.trim().trim_start_matches('-'))
}

/// How one schema field bears on the mark: whether it stores it, and whether it
/// keeps `--unset duplicate-of` from removing it. An unusable definition is `None`.
fn field_bearing(field: &Value) -> Option<(String, (bool, bool))> {
    let key = crate::list_registry::token(field["key"].as_str()?);
    if key.is_empty() {
        return None;
    }
    let explicit = ["metadata_key", "front_matter_key"]
        .iter()
        .find_map(|name| field.get(*name).filter(|value| !value.is_null()));
    let stored = explicit
        .and_then(Value::as_str)
        .map(crate::list_registry::token)
        .unwrap_or_default();
    if stored.is_empty() && explicit.is_some() && key == MARK {
        return None;
    }
    let stored = if stored.is_empty() {
        key.clone()
    } else {
        stored
    };
    if stored == MARK {
        return Some((key, (true, field["allow_unset"] == false)));
    }
    let texts = |name: &str| {
        field[name]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::trim)
            .collect::<Vec<_>>()
    };
    let mut commands = texts("commands");
    commands.retain(|command| {
        matches!(
            *command,
            "create" | "update" | "update_many" | "list" | "search" | "calendar" | "context"
        )
    });
    let names_mark = key == MARK
        || field["cli_flag"].as_str().map(flag_key).as_deref() == Some(MARK)
        || texts("cli_aliases")
            .iter()
            .any(|name| flag_key(name) == MARK);
    let updates = commands.is_empty() || commands.contains(&"update");
    Some((key, (false, names_mark && updates)))
}

/// Reads the schema fields from the settings and their own file; the last definition of a key counts.
pub(super) fn schema(pm_root: &Path, settings: &Value) -> Result<MarkSchema, PmRustError> {
    let file = crate::list_registry::optional_schema(pm_root, &settings["schema"], "fields")?;
    let fields = [
        &settings["schema"]["fields"],
        &file,
        if file["fields"].is_array() {
            &file["fields"]
        } else {
            &file["definitions"]
        },
    ]
    .into_iter()
    .filter_map(Value::as_array)
    .flatten()
    .filter_map(field_bearing)
    .collect::<BTreeMap<_, _>>();
    Ok(MarkSchema {
        stored_by_field: fields.values().any(|(stores, _)| *stores),
        clearable: !fields.values().any(|(_, keeps)| *keeps),
    })
}

/// The evidence a closure as a duplicate stores where the caller gives none.
pub(super) fn evidence(target: &str) -> [(&'static str, String); 3] {
    [
        ("resolution", format!("Duplicate of {target}")),
        (
            "expected_result",
            format!("Canonical item {target} tracks the work."),
        ),
        ("actual_result", format!("Closed as duplicate of {target}.")),
    ]
}

/// Takes the mark of an earlier closure off the item, with the reason and the
/// evidence pm wrote for it, and returns what was stored under those keys.
pub(super) fn drop_earlier(document: &mut ItemDocument) -> Vec<(&'static str, Value)> {
    let target = match document.metadata.extra.get(MARK) {
        Some(Value::String(target)) => target.clone(),
        _ => return Vec::new(),
    };
    let written = [("close_reason", format!("Duplicate of {target}"))]
        .into_iter()
        .chain(evidence(&target))
        .filter(|(key, text)| ownership_text(document, key) == *text)
        .map(|(key, text)| (key, Value::String(text)))
        .collect::<Vec<_>>();
    let found = std::iter::once((MARK, Value::String(target)))
        .chain(written)
        .collect::<Vec<_>>();
    for (key, _) in &found {
        document.metadata.extra.remove(*key);
    }
    found
}

#[cfg(test)]
#[path = "../../tests/support/duplicate_mark_unit.rs"]
mod tests;
