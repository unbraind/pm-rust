//! Static extension inventory and offline update evidence used by context.
use super::{PmRustError, Workspace, text};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::Path;

/// Certifies canonical calendar-version triples up to the locked oracle contract.
fn compatible_minimum(value: &Value) -> bool {
    let Some(value) = value.as_str() else {
        return false;
    };
    let parts: Option<Vec<u64>> = value
        .split('.')
        .map(|part| {
            part.parse()
                .ok()
                .filter(|number: &u64| number.to_string() == part)
        })
        .collect();
    parts.is_some_and(|parts| {
        parts.len() == 3
            && parts.as_slice()
                <= crate::COMPATIBLE_PM_VERSION
                    .split('.')
                    .filter_map(|part| part.parse::<u64>().ok())
                    .collect::<Vec<_>>()
                    .as_slice()
    })
}

/// Validates the supported static fields using the published manifest parser domains.
fn static_manifest_valid(manifest: &Value) -> bool {
    ["name", "version", "entry"].iter().all(|key| {
        manifest[key]
            .as_str()
            .is_some_and(|value| !value.trim().is_empty())
    }) && manifest
        .get("priority")
        .filter(|value| !value.is_null())
        .is_none_or(|value| value.as_f64().is_some_and(|value| value.fract() == 0.0))
        && manifest
            .get("capabilities")
            .filter(|value| !value.is_null())
            .is_none_or(|value| {
                value
                    .as_array()
                    .is_some_and(|values| values.iter().all(Value::is_string))
            })
}

/// Reads bounded static extension diagnostics without executing code or certifying unknown version ranges.
pub(super) fn extension_health(
    workspace: &Workspace,
    settings: &Value,
    global: Option<std::path::PathBuf>,
) -> Result<Option<Value>, PmRustError> {
    let roots = global
        .into_iter()
        .map(|root| ("global", root))
        .chain(std::iter::once(("project", workspace.pm_root().to_owned())));
    let mut copies = Vec::new();
    for (scope, root) in roots {
        let observations = std::cell::OnceCell::new();
        for entry in std::fs::read_dir(root.join("extensions"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let manifest = std::fs::read(path.join("manifest.json"))
                .ok()
                .and_then(|bytes| crate::strict_json::from_slice::<Value>(&bytes).ok())
                .unwrap_or(Value::Null);
            let configured = ["enabled", "disabled"].iter().any(|key| {
                settings["extensions"][key]
                    .as_array()
                    .is_some_and(|values| !values.is_empty())
            }) || settings["extensions"].as_object().is_some_and(|fields| {
                fields.keys().any(|key| {
                    !(matches!(key.as_str(), "enabled" | "disabled")
                        || key == "policy"
                            && fields[key]["mode"] == "off"
                            && fields[key]["trust_mode"] == "off")
                })
            });
            let rich = manifest.as_object().is_some_and(|fields| {
                fields.keys().any(|key| {
                    !matches!(
                        key.as_str(),
                        "name"
                            | "version"
                            | "entry"
                            | "description"
                            | "author"
                            | "priority"
                            | "pm_min_version"
                            | "capabilities"
                    )
                })
            });
            let version_boundary = manifest
                .get("pm_min_version")
                .filter(|value| !value.is_null())
                .is_some_and(|version| !compatible_minimum(version));
            if configured || rich || version_boundary {
                return Err(crate::collections::refusal(
                    "Native context cannot certify configured extension policy or nonminimal manifests; use --no-extension-health or the published pm CLI.",
                    2,
                    json!({"code":"unsupported_native_context"}),
                ));
            }
            let valid = static_manifest_valid(&manifest);
            let name = if valid {
                text(&manifest, "name").trim().to_owned()
            } else {
                entry.file_name().to_string_lossy().into_owned()
            };
            let ready = valid
                && std::fs::canonicalize(path.join(text(&manifest, "entry").trim()))
                    .ok()
                    .zip(std::fs::canonicalize(&path).ok())
                    .is_some_and(|(entry, root)| entry.starts_with(root));
            let directory = entry.file_name().to_string_lossy().into_owned();
            let priority = manifest["priority"].as_i64().unwrap_or(100);
            let version = valid.then(|| text(&manifest, "version").trim());
            let update = observations
                .get_or_init(|| Observations::read(&root))
                .update(&directory, &name, version);
            copies.push(CopyDiagnostic { directory, priority, named: valid, row: json!({"name":name,"scope":scope,"version":version,"status":if ready{"ok"}else{"degraded"},"update":update,"shadowed_by":null}) });
        }
    }
    Ok(summarize_copies(copies, workspace.pm_root()))
}

/// Discovered copy identity, loader precedence, and the fields exposed to context.
struct CopyDiagnostic {
    /// Directory that breaks ties between names with the same priority.
    directory: String,
    /// Manifest priority within one scope.
    priority: i64,
    /// Whether discovery could read the manifest name.
    named: bool,
    /// The published diagnostic row.
    row: Value,
}

/// Projects scope precedence, update counts, hints, and the twenty-row disclosure.
fn summarize_copies(mut copies: Vec<CopyDiagnostic>, root: &Path) -> Option<Value> {
    // A project copy wins over global. Within one layer the last candidate
    // in the loader's priority and directory order owns the manifest name.
    copies.sort_by(|a, b| {
        text(&a.row, "scope")
            .cmp(text(&b.row, "scope"))
            .then(a.priority.cmp(&b.priority))
            .then_with(|| crate::collation::compare(&a.directory, &b.directory))
    });
    let winners: BTreeMap<_, _> = copies
        .iter()
        .enumerate()
        .filter(|(_, copy)| copy.row["status"] == "ok")
        .map(|(index, copy)| {
            (
                text(&copy.row, "name").to_owned(),
                (index, copy.row["scope"].clone()),
            )
        })
        .collect();
    let mut updates = Vec::new();
    let mut packages = Vec::new();
    for (
        index,
        CopyDiagnostic {
            directory,
            named: valid,
            mut row,
            ..
        },
    ) in copies.into_iter().enumerate()
    {
        if let Some((winner, scope)) = winners.get(text(&row, "name")).filter(|_| valid) {
            if index != *winner {
                row["shadowed_by"] = scope.clone();
            } else if row["update"].is_string() {
                updates.push(scope.clone());
            }
        }
        packages.push((directory, row));
    }
    packages.sort_by(|a, b| {
        crate::collation::compare(text(&a.1, "name"), text(&b.1, "name"))
            .then_with(|| text(&a.1, "scope").cmp(text(&b.1, "scope")))
            .then_with(|| crate::collation::compare(&a.0, &b.0))
    });
    let packages: Vec<_> = packages.into_iter().map(|(_, row)| row).collect();
    if packages.is_empty() {
        return None;
    }
    let degraded = packages
        .iter()
        .filter(|package| package["status"] == "degraded")
        .count();
    let mut result = json!({"total":packages.len(),"ok":packages.len()-degraded,"degraded":degraded,"updates_available":updates.len()});
    if !updates.is_empty() {
        let mut path = root.to_string_lossy().into_owned();
        if path.ends_with(char::is_whitespace) {
            path.push(std::path::MAIN_SEPARATOR);
            path.push('.');
        }
        result["next"] = json!(
            ["project", "global"]
                .into_iter()
                .filter(|scope| updates.iter().any(|entry| entry == scope))
                .map(|scope| crate::render_pm_command([
                    "--pm-path",
                    &path,
                    "package",
                    "manage",
                    &format!("--{scope}")
                ]))
                .collect::<Vec<_>>()
        );
    }
    result["packages"] = json!(packages.iter().take(20).collect::<Vec<_>>());
    if packages.len() > 20 {
        result["truncated"] = json!(true);
    }
    Some(result)
}

/// Optional local records from the last package check in one installation scope.
struct Observations {
    /// Complete, validated managed installation identities.
    installs: Vec<Value>,
    /// Recorded check outcomes, evaluated against the installed identity.
    checks: Vec<Value>,
}

/// Reads the same bounded regular file handle that supplied the type check.
fn bounded_json(path: &Path, limit: u64, links: bool) -> Option<Value> {
    if !links && !std::fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let file = crate::changes::open_history_stream(path, links).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > limit {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > limit {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

/// Applies the managed-install record's required identity and source fields.
fn valid_install(row: &Value) -> bool {
    ["name", "directory"]
        .iter()
        .all(|k| !text(row, k).trim().is_empty())
        && matches!(row["scope"].as_str(), Some("project" | "global"))
        && [
            "manifest_version",
            "manifest_entry",
            "installed_at",
            "updated_at",
        ]
        .iter()
        .all(|k| row[k].is_string())
        && row["capabilities"]
            .as_array()
            .is_some_and(|v| v.iter().all(Value::is_string))
        && matches!(
            row["source"]["kind"].as_str(),
            Some("github" | "local" | "npm" | "builtin")
        )
        && ["input", "location"]
            .iter()
            .all(|k| row["source"][k].is_string())
        && valid_inventory(&row["contributions"])
}

/// Optional contribution declarations must validate for the managed snapshot to be usable.
fn valid_inventory(v: &Value) -> bool {
    if v.is_null() {
        return true;
    }
    let strings = |v: &Value| {
        v.as_array()
            .is_some_and(|array| array.iter().all(Value::is_string))
    };
    v["schema_version"] == 1
        && [
            "commands",
            "command_overrides",
            "command_handlers",
            "hooks",
            "flag_commands",
            "item_types",
            "item_fields",
            "relationship_kinds",
            "migrations",
            "profiles",
            "importers",
            "exporters",
            "search_providers",
            "vector_store_adapters",
            "assurance_providers",
            "parser_overrides",
            "service_overrides",
            "renderer_overrides",
        ]
        .iter()
        .all(|k| v.get(k).is_none_or(strings))
        && v.get("preflight_overrides").is_none_or(Value::is_u64)
        && ["renderer_ownership", "preflight_ownership"]
            .iter()
            .all(|k| {
                v.get(k).is_none_or(|rows| {
                    rows.as_array().is_some_and(|rows| {
                        rows.iter().all(|row| {
                            strings(&row["commands"])
                                && (*k == "preflight_ownership"
                                    || matches!(row["format"].as_str(), Some("toon" | "json"))
                                        && row["result_discriminator"].is_boolean())
                        })
                    })
                })
            })
}

/// Accepts the loose numeric core that npm accepts and compares by semantic version precedence.
fn npm_version(raw: &str) -> Option<semver::Version> {
    let raw = raw.trim().trim_start_matches(['=', 'v']).trim();
    let suffix = raw.find(['-', '+']).unwrap_or(raw.len());
    let core = raw[..suffix]
        .split('.')
        .map(str::parse::<u64>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    let [major, minor, patch] = core.as_slice() else {
        return None;
    };
    semver::Version::parse(&format!("{major}.{minor}.{patch}{}", &raw[suffix..])).ok()
}

/// Distinguishes registry names, versions, ranges and aliases from artifact locations.
fn registry_spec(spec: &str) -> bool {
    let (name, selector) = if let Some(scoped) = spec.strip_prefix('@') {
        let Some((scope, rest)) = scoped.split_once('/') else {
            return false;
        };
        if scope.is_empty() || scope.contains(['@', ':', '\\']) {
            return false;
        }
        rest.split_once('@').unwrap_or((rest, ""))
    } else {
        let (name, selector) = spec.split_once('@').unwrap_or((spec, ""));
        if selector.is_empty()
            && [".tgz", ".tar.gz", ".tar"]
                .iter()
                .any(|suffix| name.to_ascii_lowercase().ends_with(suffix))
        {
            return false;
        }
        (name, selector)
    };
    let valid_name = !name.is_empty()
        && !name.starts_with(['.', '_'])
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b));
    if let Some(alias) = selector.strip_prefix("npm:") {
        return valid_name && !alias.contains("npm:") && registry_spec(alias);
    }
    valid_name
        && !selector.starts_with('.')
        && selector
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-~^<>=*|+ ".contains(&b))
}

/// Verifies that a cached answer could have been returned for this source.
fn consistent(source: &Value, remote: &str, available: bool) -> bool {
    match source["kind"].as_str() {
        Some("github") => {
            let commit = text(source, "commit").trim().to_ascii_lowercase();
            !commit.is_empty()
                && (7..=40).contains(&remote.len())
                && remote.bytes().all(|b| b.is_ascii_hexdigit())
                && commit.starts_with(&remote.to_ascii_lowercase()) != available
        }
        Some("npm") => {
            let spec = text(source, "input")
                .trim()
                .trim_start_matches("npm:")
                .trim();
            if !registry_spec(spec) {
                return !available;
            }
            npm_version(text(source, "version"))
                .zip(npm_version(remote))
                .is_some_and(|(installed, latest)| {
                    latest.cmp_precedence(&installed).is_gt() == available
                })
        }
        _ => !available,
    }
}

impl Observations {
    /// A malformed or unavailable cache is an absence of update evidence.
    fn read(root: &Path) -> Self {
        let runtime = root.join("runtime");
        let checks = std::fs::symlink_metadata(&runtime)
            .ok()
            .filter(std::fs::Metadata::is_dir)
            .and_then(|_| {
                bounded_json(
                    &runtime.join("extension-update-observations.json"),
                    1 << 20,
                    false,
                )
            })
            .filter(|v| v["version"] == 1)
            .and_then(|mut v| v["observations"].as_array_mut().map(std::mem::take))
            .unwrap_or_default();
        if checks.is_empty() {
            return Self {
                checks,
                installs: Vec::new(),
            };
        }
        let installs = bounded_json(
            &root.join("extensions/.managed-extensions.json"),
            16 << 20,
            true,
        )
        .filter(|v| v["version"] == 1)
        .and_then(|mut v| v["entries"].as_array_mut().map(std::mem::take))
        .filter(|entries| entries.iter().all(valid_install))
        .unwrap_or_default();
        Self { installs, checks }
    }

    /// The newest consistent observation for this exact installed version and revision.
    fn update(&self, directory: &str, name: &str, version: Option<&str>) -> Option<&str> {
        let version = version?;
        let install = self
            .installs
            .iter()
            .find(|row| text(row, "directory").trim() == directory)?;
        let now = crate::mutation::claim_activity::epoch_millis(time::OffsetDateTime::now_utc())
            + 300_000;
        self.checks
            .iter()
            .filter_map(|row| {
                let field = |key| {
                    row[key]
                        .as_str()
                        .filter(|value| !value.is_empty() && value.encode_utf16().count() <= 256)
                };
                let remote = if row["remote_version"].is_null() {
                    None
                } else {
                    Some(field("remote_version")?)
                };
                let checked =
                    crate::mutation::claim_activity::parse_stored_timestamp(field("checked_at")?)?;
                let available = row["update_available"].as_bool()?;
                (checked <= now
                    && field("name")?.trim().to_lowercase() == name.trim().to_lowercase()
                    && field("installed_version")? == version
                    && field("installed_updated_at")? == text(install, "updated_at")
                    && consistent(&install["source"], remote.unwrap_or_default(), available))
                .then_some((checked, available.then_some(remote.unwrap_or("available"))))
            })
            .max_by_key(|(checked, _)| *checked)
            .and_then(|(_, version)| version)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a consistent verdict for the current installation can advertise an update.
    #[test]
    fn offline_update_evidence_is_tied_to_its_source_and_installation() {
        let github = json!({"kind":"github","commit":"abcdef01234567"});
        for (remote, available, expected) in [
            ("0123456", true, true),
            ("abcdef0", false, true),
            ("abcdef0", true, false),
            ("oops", false, false),
        ] {
            assert_eq!(consistent(&github, remote, available), expected);
        }
        let npm = json!({"kind":"npm","input":"npm:@scope/demo@latest","version":"1.0.0"});
        for (remote, available, expected) in [
            ("0.8.0", true, false),
            ("01.02.0", true, true),
            ("1.0.0+build", false, true),
            ("1.0.0-alpha", true, false),
            ("invalid", true, false),
        ] {
            assert_eq!(consistent(&npm, remote, available), expected);
        }
        for source in [
            json!({"kind":"npm","input":"file:demo","version":"1.0.0"}),
            json!({"kind":"npm","input":"demo.tgz","version":"1.0.0"}),
            json!({"kind":"local"}),
        ] {
            assert!(consistent(&source, "2.0.0", false));
            assert!(!consistent(&source, "2.0.0", true));
        }
        let current = "2026-01-02T00:00:00Z";
        let earlier = "2026-01-01T00:00:00Z";
        let install = json!({"name":"demo","directory":"pkg","scope":"project","source":{"kind":"github","input":"fixture","location":"fixture","commit":"abcdef01234567"},
            "manifest_version":"1","manifest_entry":"index.js","capabilities":[],"updated_at":current,"installed_at":earlier});
        assert!(valid_install(&install));
        let check = |time, remote, available| json!({"name":" Demo ","installed_version":"1","installed_updated_at":current,"checked_at":time,"remote_version":remote,"update_available":available});
        let mut observations = Observations {
            installs: vec![install],
            checks: vec![check(earlier, "0123456", true)],
        };
        assert_eq!(
            observations.update("pkg", "demo", Some("1")),
            Some("0123456")
        );
        assert_eq!(observations.update("pkg", "demo", Some("2")), None);
        observations.checks.push(check(current, "abcdef0", false));
        assert_eq!(observations.update("pkg", "demo", Some("1")), None);
    }

    /// The complete managed state is ignored if any declared contribution has the wrong type.
    #[test]
    fn malformed_contribution_inventory_is_unknown() {
        for invalid in [
            json!([]),
            json!({"schema_version":2}),
            json!({"schema_version":1,"commands":1}),
            json!({"schema_version":1,"profiles":[false]}),
            json!({"schema_version":1,"preflight_overrides":-1}),
            json!({"schema_version":1,"renderer_ownership":[{"commands":[]}]}),
            json!({"schema_version":1,"preflight_ownership":[{}]}),
        ] {
            assert!(!valid_inventory(&invalid));
        }
        assert!(valid_inventory(
            &json!({"schema_version":1,"commands":["list"],"renderer_ownership":[{"commands":["get"],"format":"json","result_discriminator":true}],"preflight_ownership":[{"commands":["list"]}],"preflight_overrides":0})
        ));
    }
}
