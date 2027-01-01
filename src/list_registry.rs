//! Configured lifecycle classification for native list selection.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use serde_json::{Value, json};

use crate::PmRustError;

/// Lifecycle definitions and workflow selected for one complete list read.
pub(crate) struct Lifecycle {
    /// Normalized status definitions, keyed by canonical identity.
    definitions: BTreeMap<String, (Value, f64)>,
    /// Alias tokens mapped to canonical status identities.
    aliases: BTreeMap<String, String>,
    /// The registry's `in_progress_status`: the configured name resolved through the
    /// aliases, or the published fallback (`start-task-status.js`).
    progress: String,
    /// The status a started item takes when it differs from the open status.
    started: Option<String>,
    /// Statuses that count as in-progress work: the started status and, unless the
    /// workflow names no in-progress status, the configured one.
    in_progress_work: BTreeSet<String>,
    /// Configured close target, independent of the roles assigned to it.
    close: String,
    /// The status that cancels an item: the configured one, or the first with that role.
    cancel: String,
    /// Configured fallback active status when no definition carries an active role.
    open: String,
    /// Type transition rules captured through the same workflow-file discovery as statuses.
    pub(crate) type_workflows: Value,
    /// Hierarchy definitions captured by the same settings read as lifecycle roles.
    pub(crate) hierarchy: Hierarchy,
}

impl Lifecycle {
    /// Loads embedded statuses, then optional schema-file additions and overrides.
    pub(crate) fn load(root: &Path) -> Result<Self, PmRustError> {
        let settings = crate::ownership::read_json(&root.join("settings.json"))?;
        Self::load_from_settings(root, &settings)
    }

    /// Loads sidecars using one captured settings document.
    pub(crate) fn load_from_settings(root: &Path, settings: &Value) -> Result<Self, PmRustError> {
        let mut schema = settings["schema"].clone();
        if !schema.is_object() {
            schema = json!({});
        }
        let external = optional_schema(root, &schema, "statuses")?;
        let workflow = optional_schema(root, &schema, "workflows")?;
        Ok(Self::from_values(settings, &external, &workflow))
    }

    /// Resolves an already captured schema through the native registry normalizer.
    pub(crate) fn from_values(settings: &Value, external: &Value, workflow: &Value) -> Self {
        let schema = &settings["schema"];
        let mut definitions = BTreeMap::new();
        extend_statuses(
            &mut definitions,
            schema["statuses"].as_array().into_iter().flatten().cloned(),
        );
        if definitions.is_empty() {
            extend_statuses(&mut definitions, defaults());
        }
        if let Some(entries) = external.as_array().or_else(|| {
            external["statuses"]
                .as_array()
                .or(external["definitions"].as_array())
        }) {
            extend_statuses(&mut definitions, entries.iter().cloned());
        }
        let mut aliases = BTreeMap::new();
        for (id, (definition, _)) in &definitions {
            aliases.insert(id.clone(), id.clone());
            for alias in definition["aliases"].as_array().into_iter().flatten() {
                if let Some(alias) = alias.as_str() {
                    aliases.insert(token(alias), id.clone());
                }
            }
        }
        let type_workflows = workflow
            .get("type_workflows")
            .unwrap_or(&schema["type_workflows"])
            .clone();
        let workflow = workflow.get("workflow").unwrap_or(workflow);
        let configured_progress = workflow["in_progress_status"]
            .as_str()
            .or_else(|| schema["workflow"]["in_progress_status"].as_str())
            .unwrap_or_default();
        let progress = token(crate::history::trim_evidence_line(configured_progress));
        let configured_open = workflow["open_status"]
            .as_str()
            .or_else(|| schema["workflow"]["open_status"].as_str())
            .unwrap_or_default();
        let open = token(crate::history::trim_evidence_line(configured_open));
        let open = if open.is_empty() {
            let first = ordered_status(definitions.iter(), "default_open");
            if let Some((id, _)) = first.filter(|(_, (value, _))| has_role(value, "default_open")) {
                id.clone()
            } else {
                ["open", "in_progress", "draft"]
                    .into_iter()
                    .find(|id| definitions.contains_key(*id))
                    .or(first.map(|(id, _)| id.as_str()))
                    .unwrap_or_default()
                    .to_owned()
            }
        } else {
            resolve(&aliases, &open)
        };
        let cancel = workflow
            .get("canceled_status")
            .unwrap_or(&schema["workflow"]["canceled_status"])
            .as_str()
            .map(|name| token(crate::history::trim_evidence_line(name)))
            .filter(|name| !name.is_empty())
            .or_else(|| {
                ordered_status(definitions.iter(), "default_cancel")
                    .filter(|(_, (definition, _))| has_role(definition, "default_cancel"))
                    .map(|(id, _)| id.clone())
            })
            .unwrap_or_else(|| "canceled".to_owned());
        let lifecycle = Self {
            type_workflows,
            cancel,
            hierarchy: Hierarchy::new(&settings["schema"]["relationship_kinds"]),
            definitions,
            aliases,
            progress: String::new(),
            started: None,
            in_progress_work: BTreeSet::new(),
            // The workflows file counts as soon as it has the key. A blank name or
            // another value than a text there configures nothing.
            close: workflow
                .get("close_status")
                .unwrap_or(&schema["workflow"]["close_status"])
                .as_str()
                .map(|name| token(crate::history::trim_evidence_line(name)))
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "closed".to_owned()),
            open,
        };
        let (progress, started, open_stands_in) = lifecycle.resolve_progress(&progress);
        let mut in_progress_work = BTreeSet::new();
        in_progress_work.extend(started.clone());
        if !open_stands_in {
            in_progress_work.insert(progress.clone());
        }
        Self {
            progress,
            started,
            in_progress_work,
            ..lifecycle
        }
    }

    /// Resolves the configured in-progress name to the registry's `in_progress_status`,
    /// the status a started item takes, and whether the open status stands in for it
    /// without the workflow naming one, as the published registry does since 2026.12.23.
    fn resolve_progress(&self, configured: &str) -> (String, Option<String>, bool) {
        // A configured name resolves through the aliases; a terminal one is dropped.
        let named = if configured.is_empty() {
            None
        } else {
            let status = self.canonical(configured);
            (!self.terminal(&status)).then_some(status)
        };
        // The canonical in_progress status, when it is usable and carries the built-in
        // id or the active role.
        let builtin = Some(self.canonical("in_progress")).filter(|status| {
            self.known(status)
                && !self.terminal(status)
                && (status == "in_progress" || self.role(status, "active"))
        });
        // The first unfinished status in registry order that carries the active role.
        let startable = self.definitions.iter().filter(|(id, _)| !self.terminal(id));
        let active = ordered_status(startable, "active")
            .filter(|(_, (definition, _))| has_role(definition, "active"))
            .map(|(id, _)| id.clone());
        // A configured name that resolves to the open status gives way to the built-in
        // progress status; otherwise the configured, built-in or first active status
        // wins, and the open status stands in when there is none.
        let progress = match &named {
            Some(name) if *name == self.open => builtin.clone().or_else(|| Some(name.clone())),
            _ => named.clone().or(builtin.clone()).or(active),
        }
        .unwrap_or_else(|| self.open.clone());
        // A started item takes the progress status when that is a known status other
        // than open (none of the choices above is a finished one), else the built-in progress status, else the open
        // status itself where the workflow names it as the progress status.
        let started = if progress != self.open && self.known(&progress) {
            Some(progress.clone())
        } else {
            builtin
                .or_else(|| (progress == self.open && named.is_some()).then(|| self.open.clone()))
        };
        // The open status stands in for progress only when the workflow names no
        // in-progress status and no other status takes its place.
        let open_stands_in = progress == self.open && named.is_none();
        (progress, started, open_stands_in)
    }

    /// Resolves a status token or alias to its canonical registry identity.
    pub(crate) fn canonical(&self, status: &str) -> String {
        resolve(&self.aliases, &token(status))
    }

    /// Resolves the published start status for a claimed item: the status a started
    /// item takes, or the open status.
    pub(crate) fn start_status(&self) -> String {
        self.started.clone().unwrap_or_else(|| self.open.clone())
    }

    /// Resolves the registry's in-progress status for activity advisories.
    pub(crate) fn activity_progress_status(&self) -> String {
        self.progress.clone()
    }

    /// Context compares both sides through the workflow alias registry.
    pub(crate) fn context_progress(&self, status: &str) -> bool {
        self.canonical(status) == self.activity_progress_status()
    }

    /// Returns the canonical configured open status for pause transitions.
    pub(crate) fn open_status(&self) -> String {
        self.canonical(&self.open)
    }

    /// Resolves the status that a closure stores.
    pub(crate) fn close_status(&self) -> String {
        self.canonical(&self.close)
    }

    /// Tests the configured close identity even when its roles are customized.
    pub(crate) fn closes(&self, status: &str) -> bool {
        self.canonical(status) == self.canonical(&self.close)
    }

    /// Whether a status is the one that cancels an item.
    pub(crate) fn cancels(&self, status: &str) -> bool {
        self.canonical(status) == self.canonical(&self.cancel)
    }

    /// The ids of all statuses in registry order.
    pub(crate) fn statuses(&self) -> Vec<&str> {
        let mut statuses: Vec<_> = self.definitions.iter().collect();
        statuses.sort_by(registry_order);
        statuses.into_iter().map(|(id, _)| id.as_str()).collect()
    }

    /// Recognizes a configured status token or alias for strict search filters.
    pub(crate) fn known(&self, status: &str) -> bool {
        self.definitions.contains_key(&self.canonical(status))
    }

    /// Tests a runtime role without treating an unknown status as built-in.
    pub(crate) fn role(&self, status: &str, role: &str) -> bool {
        self.definitions
            .get(&self.canonical(status))
            .is_some_and(|(definition, _)| has_role(definition, role))
    }

    /// Classifies all three published terminal roles.
    pub(crate) fn terminal(&self, status: &str) -> bool {
        ["terminal", "terminal_done", "terminal_canceled"]
            .iter()
            .any(|role| self.role(status, role))
    }

    /// Matches actionability's fallback open status when the active role set is empty.
    pub(crate) fn active_for_blocking(&self, status: &str) -> bool {
        self.role(status, "active")
            || (!self.definitions.keys().any(|id| self.role(id, "active"))
                && self.canonical(status) == self.open)
    }

    /// Applies the named open/progress buckets, retaining exact custom selectors.
    /// The progress bucket holds the in-progress work statuses and the open bucket
    /// the remaining active statuses, as the published list does.
    pub(crate) fn matches(&self, status: &str, selected: &str) -> bool {
        match selected {
            "open" => {
                self.role(status, "active")
                    && !self.in_progress_work.contains(&self.canonical(status))
            }
            "in_progress" => self.in_progress_work.contains(&self.canonical(status)),
            _ => self.canonical(status) == self.canonical(selected),
        }
    }
}

/// Adds usable status definitions, retaining their configured or positional precedence.
fn extend_statuses(
    definitions: &mut BTreeMap<String, (Value, f64)>,
    statuses: impl IntoIterator<Item = Value>,
) {
    let offset = definitions.len();
    for (index, definition) in statuses.into_iter().enumerate() {
        let id = token(crate::history::trim_evidence_line(
            definition["id"].as_str().unwrap_or_default(),
        ));
        if id.is_empty() {
            continue;
        }
        #[allow(
            clippy::cast_precision_loss,
            reason = "status arrays fit the precise range"
        )]
        let order = definition["order"]
            .as_f64()
            .unwrap_or((offset + index) as f64);
        definitions.insert(id, (definition, order));
    }
}

/// Checks the declared roles on a status definition.
fn has_role(definition: &Value, role: &str) -> bool {
    definition["roles"].as_array().is_some_and(|roles| {
        roles
            .iter()
            .filter_map(Value::as_str)
            .any(|entry| crate::history::trim_evidence_line(entry) == role)
    })
}

/// Resolves a status token through the alias table, keeping an unknown one. The second
/// spelling of the built-in `canceled` names it, unless a status declares that spelling.
fn resolve(aliases: &BTreeMap<String, String>, name: &str) -> String {
    aliases
        .get(name)
        .or_else(|| {
            (name == "cancelled")
                .then(|| aliases.get("canceled"))
                .flatten()
        })
        .cloned()
        .unwrap_or_else(|| name.to_owned())
}

/// Selects the first definition with the requested role, or the first definition overall.
fn ordered_status<'a>(
    definitions: impl Iterator<Item = (&'a String, &'a (Value, f64))>,
    role: &str,
) -> Option<(&'a String, &'a (Value, f64))> {
    definitions.min_by(|left, right| {
        has_role(&right.1.0, role)
            .cmp(&has_role(&left.1.0, role))
            .then_with(|| registry_order(left, right))
    })
}

/// Compares two statuses by their configured order, and by their id where that is equal.
#[allow(
    clippy::float_cmp,
    reason = "the published registry compares order numbers with JavaScript equality"
)]
fn registry_order(
    left: &(&String, &(Value, f64)),
    right: &(&String, &(Value, f64)),
) -> std::cmp::Ordering {
    let (left_order, right_order) = (left.1.1, right.1.1);
    // `-0.0` and `0` are equal there, so numerically equal orders reach the ID tie-breaker
    // instead of `total_cmp`'s zero ordering.
    let order = if left_order == right_order {
        std::cmp::Ordering::Equal
    } else {
        left_order.total_cmp(&right_order)
    };
    order.then_with(|| crate::collation::compare(left.0, right.0))
}

#[cfg(test)]
mod activity_progress_tests {
    use super::*;

    #[test]
    fn blank_progress_falls_back_to_the_ordered_active_role() {
        let settings = json!({"schema":{
            "statuses":[
                {"id":"zeta","order":10,"roles":["active"]},
                {"id":"alpha","order":10,"roles":["active"]},
                {"id":"closed","order":1,"roles":["terminal"]},
                {"id":"later","order":20,"roles":["active"]}
            ],
            "workflow":{"in_progress_status":" ", "open_status":"absent"}
        }});
        assert_eq!(
            Lifecycle::from_values(&settings, &Value::Null, &Value::Null)
                .activity_progress_status(),
            "alpha"
        );
    }

    #[test]
    fn negative_zero_order_ties_with_zero_before_the_id_tie_breaker() {
        // The published registry treats -0.0 and 0 as the same order, so the
        // selection falls to the ID tie-breaker instead of `total_cmp`, which
        // orders -0.0 first and would pick zeta.
        let settings = json!({"schema":{
            "statuses":[
                {"id":"zeta","order":-0.0,"roles":["active"]},
                {"id":"alpha","order":0,"roles":["active"]},
                {"id":"closed","order":1,"roles":["terminal"]}
            ],
            "workflow":{"in_progress_status":" ", "open_status":"absent"}
        }});
        assert_eq!(
            Lifecycle::from_values(&settings, &Value::Null, &Value::Null)
                .activity_progress_status(),
            "alpha"
        );
    }
}

/// Returns the canonical built-in roles when no statuses are configured.
pub(crate) fn defaults() -> Vec<Value> {
    [
        ("draft", vec!["draft"]),
        ("open", vec!["active", "default_open"]),
        ("in_progress", vec!["active"]),
        ("blocked", vec!["blocked"]),
        ("closed", vec!["terminal", "terminal_done", "default_close"]),
        (
            "canceled",
            vec!["terminal", "terminal_canceled", "default_cancel"],
        ),
    ]
    .into_iter()
    .map(|(id, roles)| json!({"id":id,"roles":roles}))
    .collect()
}

/// Normalizes case, whitespace and hyphen runs as the published status registry does.
pub(crate) fn token(value: &str) -> String {
    value
        .trim()
        .to_lowercase()
        .split(|c: char| c == '-' || c.is_whitespace())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("_")
}

/// Supplies the published preview scaffold defaults without changing observational reads.
pub(crate) fn default_schema(name: &str) -> Value {
    if name == "statuses" {
        json!({"statuses":defaults()})
    } else {
        json!({"workflow":{"draft_status":"draft","open_status":"open","in_progress_status":"in_progress","blocked_status":"blocked","close_status":"closed","canceled_status":"canceled"}})
    }
}

/// Discovers explicit schema locations or the published default sidecar path.
pub(crate) fn schema_path(root: &Path, schema: &Value, name: &str) -> std::path::PathBuf {
    root.join(
        schema["files"][name]
            .as_str()
            .unwrap_or(&format!("schema/{name}.json")),
    )
}

/// Loads optional runtime schema data without requiring the scaffold to exist.
pub(crate) fn optional_schema(
    root: &Path,
    schema: &Value,
    name: &str,
) -> Result<Value, PmRustError> {
    let path = schema_path(root, schema, name);
    match fs::read(&path) {
        Ok(bytes) => Ok(crate::strict_json::from_slice(&bytes).unwrap_or(Value::Null)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Value::Null),
        Err(source) => Err(PmRustError::Io { path, source }),
    }
}

#[cfg(test)]
#[path = "../tests/support/list_registry_unit.rs"]
mod tests;

/// Declarative hierarchy direction indexed by canonical kind and aliases.
pub(crate) struct Hierarchy(BTreeMap<String, bool>);

impl Hierarchy {
    /// Builds the built-in registry with explicit custom hierarchy definitions.
    pub(crate) fn new(definitions: &Value) -> Self {
        let mut kinds = BTreeMap::new();
        for (kind, source_parent) in [
            ("parent", false),
            ("child_of", false),
            ("epic", false),
            ("child", true),
            ("parent_child", true),
            ("task", true),
        ] {
            kinds.insert(kind.to_owned(), source_parent);
        }
        for definition in definitions.as_array().into_iter().flatten() {
            if definition["hierarchy"] != true {
                continue;
            }
            if let Some(kind) = definition["kind"].as_str() {
                let source_parent = definition["hierarchyDirection"] == "source_parent";
                kinds.insert(token(kind), source_parent);
                for alias in definition["aliases"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    kinds.insert(token(alias), source_parent);
                }
            }
        }
        Self(kinds)
    }

    /// Resolves a relationship token to whether its source is the parent.
    pub(crate) fn source_parent(&self, kind: &str) -> Option<bool> {
        self.0.get(&token(kind)).copied()
    }
}
