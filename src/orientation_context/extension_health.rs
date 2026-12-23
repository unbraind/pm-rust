//! Static extension inventory and offline update evidence used by context.
use super::{PmRustError, Workspace, text};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{self, ErrorKind, Read as _};
use std::path::{Component, Path, PathBuf};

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
    now: time::OffsetDateTime,
) -> Result<Option<Value>, PmRustError> {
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
    if configured {
        return Err(extension_health_boundary());
    }
    let roots = global
        .into_iter()
        .map(|root| ("global", root))
        // Use the published read spelling for lexical resolution. The entry
        // and package root are still canonicalized independently below.
        .chain(std::iter::once((
            "project",
            workspace.read_pm_root().to_owned(),
        )));
    let mut copies = Vec::new();
    for (scope, root) in roots {
        let observations = std::cell::OnceCell::new();
        let (directories, incomplete) = extension_directories(&root.join("extensions"));
        if incomplete {
            copies.push(CopyDiagnostic::unavailable("extensions", scope));
        }
        for entry in directories {
            let path = entry.path();
            let manifest = manifest_for_context(&path)?.unwrap_or(Value::Null);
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
            if rich || version_boundary {
                return Err(extension_health_boundary());
            }
            let valid = static_manifest_valid(&manifest);
            let name = if valid {
                text(&manifest, "name").trim().to_owned()
            } else {
                entry.file_name().to_string_lossy().into_owned()
            };
            let ready = valid && entry_contained(&path, text(&manifest, "entry").trim());
            let directory = entry.file_name().to_string_lossy().into_owned();
            let priority = manifest["priority"].as_f64().unwrap_or(100.0);
            let version = valid.then(|| text(&manifest, "version").trim());
            let update = observations
                .get_or_init(|| Observations::read(&root))
                .update(&directory, &name, version, now);
            copies.push(CopyDiagnostic { directory, priority, named: valid, row: json!({"name":name,"scope":scope,"version":version,"status":if ready{"ok"}else{"degraded"},"update":update,"shadowed_by":null}) });
        }
    }
    Ok(summarize_copies(copies, workspace.query_pm_root()))
}

/// Reports static extension policies and manifests outside the native inventory slice.
fn extension_health_boundary() -> PmRustError {
    crate::collections::refusal(
        "Native context cannot certify configured extension policy or nonminimal manifests; use --no-extension-health or the published pm CLI.",
        2,
        json!({"code":"unsupported_native_context"}),
    )
}

/// Normalizes an absolute path without following symlinks.
fn normalize_absolute(path: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for component in path.components() {
        if component == Component::ParentDir {
            resolved.pop();
        } else {
            resolved.push(component);
        }
    }
    resolved
}

/// Uses component boundaries for lexical containment on non-Windows hosts.
#[cfg(not(windows))]
fn lexically_within(entry: &Path, root: &Path) -> bool {
    entry.starts_with(root)
}

/// Compares equivalent Windows drive and share prefixes without rewriting the path to be opened.
#[cfg(windows)]
fn windows_prefix_matches(left: Option<Component<'_>>, right: Option<Component<'_>>) -> bool {
    use std::path::Prefix::{Disk, UNC, VerbatimDisk, VerbatimUNC};
    let (Some(Component::Prefix(left)), Some(Component::Prefix(right))) = (left, right) else {
        return false;
    };
    match (left.kind(), right.kind()) {
        (Disk(left) | VerbatimDisk(left), Disk(right) | VerbatimDisk(right)) => {
            left.eq_ignore_ascii_case(&right)
        }
        (
            UNC(left_server, left_share) | VerbatimUNC(left_server, left_share),
            UNC(right_server, right_share) | VerbatimUNC(right_server, right_share),
        ) => {
            left_server.eq_ignore_ascii_case(right_server)
                && left_share.eq_ignore_ascii_case(right_share)
        }
        (left, right) => left == right,
    }
}

/// Compares logical components even when only one Windows path uses an extended-length spelling.
#[cfg(windows)]
fn lexically_within(entry: &Path, root: &Path) -> bool {
    let mut entry = entry.components();
    let mut root = root.components();
    // Windows canonicalize supplies extended-length syntax for the workspace root.
    windows_prefix_matches(root.next(), entry.next())
        && root.all(|part| {
            entry
                .next()
                .is_some_and(|candidate| match (part, candidate) {
                    (Component::Normal(left), Component::Normal(right)) => {
                        left.eq_ignore_ascii_case(right)
                    }
                    _ => part == candidate,
                })
        })
}

/// Returns the tail of a drive-relative entry resolved against a same-drive package.
///
/// The locked `@unbrained/pm-cli@2026.12.20` loader (`dist/core/extensions/loader.js`
/// in `tests/oracle/package-lock.json`'s package) calls `path.resolve(package, entry)`
/// before its lexical and realpath checks. Node's Windows resolver matches disk
/// letters case-insensitively. A different drive or a UNC device cannot supply
/// the base for a drive-relative entry.
#[cfg(any(test, windows))]
fn same_drive_relative_tail<'a>(root: &[u8], entry: &'a str) -> Option<&'a str> {
    match (root, entry.as_bytes()) {
        ([drive, b':', b'\\' | b'/', ..], [device, b':', tail @ ..])
            if drive.is_ascii_alphabetic()
                && drive.eq_ignore_ascii_case(device)
                && !matches!(tail.first(), Some(b'\\' | b'/')) =>
        {
            entry.get(2..)
        }
        _ => None,
    }
}

/// Maps a Windows same-drive entry to a package-relative path before joining.
#[cfg(windows)]
fn join_extension_entry(root: &Path, entry: &str) -> PathBuf {
    same_drive_relative_tail(root.as_os_str().as_encoded_bytes(), entry)
        .map_or_else(|| root.join(entry), |tail| root.join(format!(r".\{tail}")))
}

/// Joins paths using the native separator and absolute-path semantics on other hosts.
#[cfg(not(windows))]
fn join_extension_entry(root: &Path, entry: &str) -> PathBuf {
    root.join(entry)
}

/// Checks the lexically resolved entry before checking its physical target.
fn entry_contained(root: &Path, entry: &str) -> bool {
    std::path::absolute(root).is_ok_and(|root| {
        let root = normalize_absolute(&root);
        // The published loader probes the lexically resolved target.
        let entry = normalize_absolute(&join_extension_entry(&root, entry));
        lexically_within(&entry, &root)
            && std::fs::canonicalize(entry)
                .ok()
                .zip(std::fs::canonicalize(root).ok())
                .is_some_and(|(entry, root)| entry.starts_with(root))
    })
}

/// Enumerates regular extension directories and retains an incomplete-inventory signal.
fn extension_directories(path: &Path) -> (Vec<std::fs::DirEntry>, bool) {
    let entries = match std::fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) => return (Vec::new(), error.kind() != ErrorKind::NotFound),
    };
    let mut directories = Vec::new();
    let mut incomplete = false;
    for entry in entries {
        let inspected = entry.and_then(|entry| entry.file_type().map(|kind| (entry, kind)));
        incomplete |= inspected.is_err();
        directories.extend(
            inspected
                .ok()
                .filter(|(_, kind)| kind.is_dir())
                .map(|(entry, _)| entry),
        );
    }
    (directories, incomplete)
}

/// Admits a manifest only if context can certify its ranking declarations.
pub(super) fn manifest_for_context(directory: &Path) -> Result<Option<Value>, PmRustError> {
    read_manifest(directory).map_err(|_| {
        crate::collections::refusal(
            "Native context cannot certify context_relevance service overrides in an unreadable or oversized extension manifest; use the published pm CLI.",
            2,
            json!({"code":"unsupported_native_context"}),
        )
    })
}

/// Distinguishes an absent manifest from one whose contents cannot be certified.
fn read_manifest(directory: &Path) -> io::Result<Option<Value>> {
    let path = directory.join("manifest.json");
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let file = crate::changes::open_history_stream(&path, true)?;
    let bytes = read_bounded(file, 1 << 20).ok_or_else(|| {
        io::Error::new(
            ErrorKind::InvalidData,
            "manifest is not a bounded regular file",
        )
    })?;
    crate::strict_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))
}

/// Discovered copy identity, loader precedence, and the fields exposed to context.
struct CopyDiagnostic {
    /// Directory that breaks ties between names with the same priority.
    directory: String,
    /// Manifest priority within one scope.
    priority: f64,
    /// Whether discovery could read the manifest name.
    named: bool,
    /// The published diagnostic row.
    row: Value,
}

impl CopyDiagnostic {
    /// Discloses a scope whose installed copies could not all be inspected.
    fn unavailable(directory: &str, scope: &str) -> Self {
        Self {
            directory: directory.to_owned(),
            priority: 100.0,
            named: false,
            row: json!({"name":directory,"scope":scope,"version":null,"status":"degraded","update":null,"shadowed_by":null}),
        }
    }
}

/// Projects scope precedence, update counts, hints, and the twenty-row disclosure.
fn summarize_copies(mut copies: Vec<CopyDiagnostic>, root: &Path) -> Option<Value> {
    // A project copy wins over global. Within one layer the last candidate
    // in the loader's priority and directory order owns the manifest name.
    copies.sort_by(|a, b| {
        text(&a.row, "scope")
            .cmp(text(&b.row, "scope"))
            .then_with(|| {
                a.priority
                    .partial_cmp(&b.priority)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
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
fn bounded_bytes(path: &Path, limit: u64, links: bool) -> Option<Vec<u8>> {
    if !links && !std::fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    read_bounded(
        crate::changes::open_history_stream(path, links).ok()?,
        limit,
    )
}

/// Reads at most the limit plus one byte from the same handle used to check file type.
fn read_bounded(file: std::fs::File, limit: u64) -> Option<Vec<u8>> {
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return None;
    }
    // Count bytes from the bounded handle itself: a size sampled at open
    // can differ from what a growing or shrinking file actually supplies.
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .ok()
        .filter(|&read| read as u64 <= limit)
        .map(|_| bytes)
}

/// Parses one bounded local JSON snapshot.
fn bounded_json(path: &Path, limit: u64, links: bool) -> Option<Value> {
    serde_json::from_slice(&bounded_bytes(path, limit, links)?).ok()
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

/// Normalizes manifest and managed names for offline identity matching.
fn normalized_name(name: &str) -> String {
    name.trim().to_lowercase()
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
    fn update(
        &self,
        directory: &str,
        name: &str,
        version: Option<&str>,
        now: time::OffsetDateTime,
    ) -> Option<&str> {
        let version = version?;
        let name = normalized_name(name);
        let install = self.installs.iter().find(|row| {
            text(row, "directory").trim() == directory
                && normalized_name(text(row, "name")) == name
                && text(row, "manifest_version").trim() == version
        })?;
        let cutoff = crate::mutation::claim_activity::epoch_millis(now) + 300_000;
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
                (checked <= cutoff
                    && normalized_name(field("name")?) == name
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
#[expect(
    clippy::expect_used,
    reason = "temporary fixture setup must fail the test immediately"
)]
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
        let now =
            time::OffsetDateTime::parse(current, &time::format_description::well_known::Rfc3339)
                .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
        let check = |time, remote, available| json!({"name":" Demo ","installed_version":"1","installed_updated_at":current,"checked_at":time,"remote_version":remote,"update_available":available});
        let mut observations = Observations {
            installs: vec![install],
            checks: vec![check(earlier, "0123456", true)],
        };
        assert_eq!(
            observations.update("pkg", "demo", Some("1"), now),
            Some("0123456")
        );
        assert_eq!(observations.update("pkg", "demo", Some("2"), now), None);
        observations.checks.push(check(current, "abcdef0", false));
        assert_eq!(observations.update("pkg", "demo", Some("1"), now), None);
    }

    /// Writes a ready minimal manifest with a deliberately selected discovery priority.
    fn ready_copy(root: &Path, directory: &str, priority: &str) {
        let path = root.join("extensions").join(directory);
        std::fs::create_dir_all(&path).expect("create extension directory");
        std::fs::write(path.join("index.js"), "export {};").expect("write fixture entry");
        std::fs::write(
            path.join("manifest.json"),
            format!(r#"{{"name":"demo","version":"1","entry":"index.js","priority":{priority}}}"#),
        )
        .expect("write fixture manifest");
    }

    /// Integer-valued decimal priorities sort exactly like integer spellings.
    #[test]
    fn decimal_priorities_still_select_the_same_copy() {
        let dir = tempfile::tempdir().expect("create project");
        let root = dir.path().join(".agents/pm");
        ready_copy(&root, "a", "2.0");
        ready_copy(&root, "b", "50");
        std::fs::write(root.join("settings.json"), "{}").expect("write project settings");
        let workspace = Workspace::discover(dir.path()).expect("discover fixture project");
        let now = time::OffsetDateTime::UNIX_EPOCH;
        let health = extension_health(&workspace, &json!({}), None, now)
            .expect("inspect extensions")
            .expect("extension health row");
        assert_eq!(health["packages"][0]["shadowed_by"], "project");
        assert_eq!(health["packages"][1]["shadowed_by"], Value::Null);
    }

    /// An existing but unreadable inventory is disclosed beside a healthy scope.
    #[test]
    fn incomplete_inventory_degrades_only_its_scope() {
        let dir = tempfile::tempdir().expect("create project");
        let root = dir.path().join(".agents/pm");
        ready_copy(&root, "demo", "2");
        std::fs::write(root.join("settings.json"), "{}").expect("write project settings");
        let global = dir.path().join("global");
        std::fs::create_dir_all(&global).expect("create global scope");
        let workspace = Workspace::discover(dir.path()).expect("discover fixture project");
        let now = time::OffsetDateTime::UNIX_EPOCH;
        let health = || {
            extension_health(&workspace, &json!({}), Some(global.clone()), now)
                .expect("inspect extensions")
                .expect("extension health row")
        };
        let empty = health();
        assert_eq!(empty["total"], 1);
        assert_eq!(empty["degraded"], 0);
        std::fs::write(global.join("extensions"), "not a directory")
            .expect("replace global inventory with a file");
        let incomplete = health();
        assert_eq!(incomplete["total"], 2);
        assert_eq!(incomplete["degraded"], 1);
        assert_eq!(incomplete["packages"][1]["scope"], "global");
        assert_eq!(incomplete["packages"][1]["status"], "degraded");
    }

    /// Distinguishes absent manifests from entries whose target cannot be opened.
    #[cfg(unix)]
    #[test]
    fn dangling_manifest_is_not_absent() {
        let directory = tempfile::tempdir().expect("create project");
        assert!(
            read_manifest(directory.path())
                .expect("inspect absent manifest")
                .is_none()
        );
        std::os::unix::fs::symlink("missing.json", directory.path().join("manifest.json"))
            .expect("create dangling manifest");
        assert!(read_manifest(directory.path()).is_err());
        let file = directory.path().join("not-a-directory");
        std::fs::write(&file, "").expect("write non-directory fixture");
        assert!(read_manifest(&file).is_err());
    }

    /// The independent lexical and canonical checks both reject out-of-scope paths.
    #[cfg(unix)]
    #[test]
    fn extension_entry_requires_lexical_and_canonical_containment() {
        let dir = tempfile::tempdir().expect("create project");
        let root = dir.path().join("extension");
        let other = dir.path().join("other");
        std::fs::create_dir(&root).expect("create extension directory");
        std::fs::create_dir(&other).expect("create sibling directory");
        std::fs::write(root.join("entry.mjs"), "export {};").expect("write extension entry");
        std::fs::write(other.join("entry.mjs"), "export {};").expect("write sibling entry");
        std::os::unix::fs::symlink(&root, other.join("back"))
            .expect("link sibling back to fixture");
        std::os::unix::fs::symlink(&other, root.join("out")).expect("link fixture to sibling");
        assert!(!entry_contained(&root, "../other/back/entry.mjs"));
        assert!(!entry_contained(&root, "out/entry.mjs"));
        assert!(entry_contained(&root, "unused/../entry.mjs"));
        assert!(entry_contained(
            &root,
            root.join("entry.mjs").to_str().expect("entry path")
        ));
        assert!(!entry_contained(&root, "missing.mjs"));
    }

    /// Exercises the locked loader's Windows device selection on every test host.
    #[test]
    fn windows_drive_relative_entries_use_the_same_drive_package() {
        for (root, entry, tail) in [
            (r"C:\tracker\demo", "C:entry.mjs", Some("entry.mjs")),
            (
                "C:/tracker/demo",
                "c:unused/../entry.mjs",
                Some("unused/../entry.mjs"),
            ),
            (r"c:\tracker\demo", r"C:..\entry.mjs", Some(r"..\entry.mjs")),
            (r"C:\tracker\demo", "C:", Some("")),
            (r"C:\tracker\demo", "D:entry.mjs", None),
            (r"C:\tracker\demo", r"c:\entry.mjs", None),
            (r"C:\tracker\demo", "C:/entry.mjs", None),
            (r"C:\tracker\demo", "entry.mjs", None),
            (r"C:\tracker\demo", r"\entry.mjs", None),
            (r"C:\tracker\demo", "é:entry.mjs", None),
            (r"\\server\share\demo", "C:entry.mjs", None),
            (r"\\?\C:\tracker\demo", "C:entry.mjs", None),
            (r"1:\tracker\demo", "1:entry.mjs", None),
            // Repeat rejected cases for forward-slash package spellings.
            ("C:/tracker/demo", "D:entry.mjs", None),
            ("C:/tracker/demo", "C:/entry.mjs", None),
            ("1:/tracker/demo", "1:entry.mjs", None),
        ] {
            assert_eq!(
                same_drive_relative_tail(root.as_bytes(), entry),
                tail,
                "{root:?}, {entry:?}"
            );
        }
    }

    /// Extended-length prefixes are equivalent only within the same volume or share.
    #[cfg(windows)]
    #[test]
    fn lexical_containment_accepts_equivalent_windows_prefixes() {
        for (root, entry, within) in [
            (r"\\?\C:\Tracker\demo", r"c:\tracker\demo\entry.mjs", true),
            (r"C:\tracker\demo", r"\\?\C:\tracker\demo\entry.mjs", true),
            (
                r"\\?\C:\tracker\demo",
                r"\\?\C:\tracker\demo\entry.mjs",
                true,
            ),
            (r"\\?\C:\tracker\demo", r"D:\tracker\demo\entry.mjs", false),
            (
                r"\\?\C:\tracker\demo",
                r"C:\tracker\demo-other\entry.mjs",
                false,
            ),
            (r"\\?\C:\tracker\demo", r"C:\tracker", false),
            (r"\\?\C:\tracker\demo", r"tracker\demo\entry.mjs", false),
            (
                r"\\?\UNC\fixture\share\demo",
                r"\\FIXTURE\Share\demo\entry.mjs",
                true,
            ),
            (
                r"\\fixture\share\demo",
                r"\\?\UNC\fixture\share\demo\entry.mjs",
                true,
            ),
            (
                r"\\?\UNC\fixture\share\demo",
                r"\\other\share\demo\entry.mjs",
                false,
            ),
            (
                r"\\?\UNC\fixture\share\demo",
                r"\\fixture\other\demo\entry.mjs",
                false,
            ),
            (
                r"\\FIXTURE\Share\demo",
                r"\\fixture\share\demo\entry.mjs",
                true,
            ),
            (
                r"\\?\UNC\fixture\share\demo",
                r"\\?\UNC\FIXTURE\Share\demo\entry.mjs",
                true,
            ),
            (r"\\?\UNC\fixture\share\demo", r"C:\demo\entry.mjs", false),
            (r"\\.\fixture\demo", r"\\.\fixture\demo\entry.mjs", true),
        ] {
            assert_eq!(
                lexically_within(Path::new(entry), Path::new(root)),
                within,
                "{root:?}, {entry:?}"
            );
        }
    }

    /// The manifest reader refuses a regular file above its byte limit before parsing.
    #[test]
    fn oversized_manifest_exceeds_read_bound() {
        let dir = tempfile::tempdir().expect("create project");
        ready_copy(dir.path(), "demo", "2");
        let package = dir.path().join("extensions/demo");
        assert!(read_manifest(&package).expect("read manifest").is_some());
        let path = package.join("manifest.json");
        let mut bytes = std::fs::read(&path).expect("read the fixture manifest");
        bytes.resize((1 << 20) + 1, b' ');
        std::fs::write(path, bytes).expect("write the oversized manifest");
        assert!(read_manifest(&package).is_err());
    }

    /// A directory is never a readable manifest or an optional JSON snapshot.
    #[test]
    fn directory_is_not_a_bounded_manifest() {
        let project = tempfile::tempdir().expect("create project");
        let path = project.path().join("manifest.json");
        assert!(
            read_manifest(project.path())
                .expect("read manifest")
                .is_none()
        );
        std::fs::create_dir(&path).expect("create directory in place of manifest");
        let file = crate::changes::open_directory_fixture(&path).expect("open directory fixture");
        assert!(file.metadata().expect("read directory metadata").is_dir());
        assert!(read_bounded(file, 64).is_none());
        assert!(read_manifest(project.path()).is_err());
        assert!(bounded_bytes(&path, 64, false).is_none());
        std::fs::remove_dir(&path).expect("remove directory fixture");
        std::fs::write(&path, "{}").expect("write fixture manifest");
        assert_eq!(
            read_manifest(project.path()).expect("read manifest"),
            Some(json!({}))
        );
        assert_eq!(
            bounded_bytes(&path, 64, false).as_deref(),
            Some(b"{}".as_slice())
        );
    }

    /// On Windows, an inaccessible existing manifest is not an absent declaration.
    #[cfg(windows)]
    #[test]
    fn windows_manifest_open_failures_are_not_absence() {
        use std::os::windows::fs::OpenOptionsExt as _;

        let project = tempfile::tempdir().expect("create project");
        let path = project.path().join("manifest.json");
        std::fs::write(&path, "{}").expect("write fixture manifest");
        let exclusive = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .expect("open exclusive handle");
        assert!(
            std::fs::symlink_metadata(&path)
                .expect("inspect exclusive manifest metadata")
                .is_file()
        );
        assert_eq!(
            read_manifest(project.path())
                .expect_err("exclusive handle prevents opening the manifest")
                .raw_os_error(),
            Some(32)
        );
        drop(exclusive);
        assert_eq!(
            read_manifest(project.path()).expect("read manifest"),
            Some(json!({}))
        );
        let invalid = project.path().join("invalid\0name");
        assert_eq!(
            read_manifest(&invalid)
                .expect_err("invalid name is not an absent manifest")
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }

    /// The SDK refuses to certify a FIFO manifest without waiting for a writer.
    #[cfg(unix)]
    #[test]
    fn context_refuses_a_fifo_manifest_without_waiting_for_a_writer() {
        let dir = tempfile::tempdir().expect("create project");
        let root = dir.path().join(".agents/pm");
        ready_copy(&root, "demo", "2");
        std::fs::write(root.join("settings.json"), "{}").expect("write project settings");
        let manifest = root.join("extensions/demo/manifest.json");
        std::fs::remove_file(&manifest).expect("remove the regular manifest");
        // rustix has no mkfifoat on Apple targets, so use the portable mkfifo utility.
        let created = std::process::Command::new("mkfifo")
            .args(["-m", "400"])
            .arg(&manifest)
            .status()
            .expect("run mkfifo");
        assert!(created.success(), "create FIFO manifest");
        let (sender, receiver) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let context = Workspace::discover(dir.path()).and_then(|workspace| {
                workspace.context_with_global(
                    &crate::ContextOptions::default(),
                    "2026-01-02T00:00:00Z",
                    None,
                )
            });
            sender.send(context).expect("send context result");
        });
        let result = receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("context must not wait for a manifest writer");
        worker.join().expect("complete context request");
        assert!(result.is_err());
    }

    /// A reused directory cannot borrow a different installation's source or revision.
    #[test]
    fn observation_requires_the_manifest_identity() {
        let clock = "1970-01-01T00:00:00Z";
        let matching = json!({"directory":"demo","name":" Demo ","manifest_version":"1",
            "source":{"kind":"github","commit":"abcdef01234567"},"updated_at":clock});
        let mut evidence = Observations {
            installs: vec![matching.clone()],
            checks: vec![
                json!({"name":"DEMO","installed_version":"1","installed_updated_at":clock,
                "remote_version":"123456789abc","update_available":true,"checked_at":clock}),
            ],
        };
        let update = |evidence: &Observations| {
            evidence
                .update("demo", "demo", Some("1"), time::OffsetDateTime::UNIX_EPOCH)
                .is_some()
        };
        assert!(update(&evidence));
        for (field, wrong) in [("name", "former-package"), ("manifest_version", "0")] {
            evidence.installs[0] = matching.clone();
            evidence.installs[0][field] = json!(wrong);
            assert!(!update(&evidence), "{field}");
        }
    }

    /// The request clock defines the inclusive five-minute observation bound.
    #[test]
    fn observation_cutoff_uses_the_request_clock() {
        let clock = "1970-01-01T00:00:00Z";
        let mut evidence = Observations {
            installs: vec![
                json!({"directory":"demo","name":"demo","manifest_version":"1",
                "source":{"kind":"github","commit":"abcdef01234567"},"updated_at":clock}),
            ],
            checks: vec![
                json!({"name":"demo","installed_version":"1","installed_updated_at":clock,
                "remote_version":"123456789abc","update_available":true,"checked_at":"1970-01-01T00:05:01Z"}),
            ],
        };
        let update = |evidence: &Observations| {
            evidence
                .update("demo", "demo", Some("1"), time::OffsetDateTime::UNIX_EPOCH)
                .is_some()
        };
        assert!(!update(&evidence));
        evidence.checks[0]["checked_at"] = json!("1970-01-01T00:05:00Z");
        assert!(update(&evidence));
    }

    /// Optional cache inputs must name a real registry selector or repository verdict.
    #[test]
    fn offline_verdict_source_boundaries() {
        for (spec, registry) in [
            ("@scope", false),
            ("@/demo", false),
            ("@sc:ope/demo", false),
            ("@scope/demo", true),
            ("demo.tar@latest", true),
            ("demo@npm:old@^1.0", true),
            ("demo@npm:old@npm:other", false),
            ("@npm:recover", false),
            (".demo", false),
            ("@", false),
            ("demo@../previous", false),
            ("demo@https://example.invalid/a.tgz", false),
        ] {
            assert_eq!(registry_spec(spec), registry, "{spec}");
        }
        assert!(npm_version("1.2").is_none());
        assert!(npm_version("1.2.3.4").is_none());
        let installed = json!({"kind":"github","commit":"abcdef01234567"});
        assert!(!consistent(&installed, "012345x89abc", true));
        assert!(!consistent(
            &json!({"kind":"github","commit":" "}),
            "123456789abc",
            true
        ));
    }

    /// Rejects stale or malformed offline rows while retaining an applicable earlier check.
    #[test]
    fn offline_observation_rows_validate_every_identity_field() {
        let clock = "1970-01-01T00:00:00Z";
        let initial = json!({"directory":"demo","name":"demo","manifest_version":"1",
            "source":{"kind":"github","commit":"abcdef01234567"},"updated_at":clock});
        let check = json!({"name":"demo","installed_version":"1","installed_updated_at":clock,
            "remote_version":"123456789abc","update_available":true,"checked_at":clock});
        let mut evidence = Observations {
            installs: vec![initial.clone()],
            checks: vec![check.clone()],
        };
        let update = |evidence: &Observations| {
            evidence
                .update("demo", "demo", Some("1"), time::OffsetDateTime::UNIX_EPOCH)
                .is_some()
        };
        assert!(update(&evidence));
        for (field, invalid) in [
            ("name", json!("")),
            ("name", json!("old")),
            ("name", json!("a".repeat(257))),
            ("installed_version", json!("0")),
            ("installed_updated_at", json!("1969-12-31T00:00:00Z")),
            ("remote_version", Value::Null),
            ("remote_version", json!(5)),
        ] {
            evidence.checks[0] = check.clone();
            evidence.checks[0][field] = invalid;
            assert!(!update(&evidence), "{field}");
        }
        evidence.checks[0] = check;
        evidence.installs[0]["directory"] = json!("renamed");
        assert!(!update(&evidence));
    }

    /// A malformed record cannot lend its source to another discovered copy.
    #[test]
    fn invalid_managed_install_fields_are_rejected() {
        let row = json!({"directory":"demo","name":"demo","scope":"project",
            "manifest_version":"1.0","manifest_entry":"index.js",
            "installed_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-01T00:00:00Z",
            "source":{"kind":"npm","input":"demo","location":"demo"},"capabilities":[]});
        assert!(valid_install(&row));
        for field in ["directory", "manifest_entry", "capabilities"] {
            let mut invalid = row.clone();
            invalid[field] = Value::Null;
            assert!(!valid_install(&invalid), "{field}");
        }
        let mut invalid = row;
        invalid["source"]["location"] = Value::Null;
        assert!(!valid_install(&invalid));
    }

    /// A tracker spelling ending in whitespace survives the CLI's argument trim.
    #[test]
    fn upgrade_hint_preserves_a_trailing_space_in_the_tracker() {
        let root = Path::new("tracker ");
        let mut copy = CopyDiagnostic::unavailable("demo", "project");
        copy.named = true;
        copy.row["status"] = json!("ok");
        copy.row["update"] = json!("2.0.0");
        let health = summarize_copies(vec![copy], root).expect("extension health");
        let command = health["next"][0].as_str().expect("upgrade hint");
        let args = crate::parse_command_args(command).expect("executable hint");
        assert_eq!(args[2], format!("tracker {}.", std::path::MAIN_SEPARATOR));
    }

    /// A directory at the observation path is unavailable evidence.
    #[test]
    fn optional_cache_must_be_a_regular_file() {
        let dir = tempfile::tempdir().expect("create project");
        let path = dir.path().join("observations.json");
        std::fs::create_dir(&path).expect("create non-regular cache");
        assert!(bounded_json(&path, 1024, false).is_none());
    }

    /// Context trusts an npm alias only when both the installed name and its registry target are valid.
    #[test]
    fn context_offline_update_checks_the_whole_alias() {
        let project = tempfile::tempdir().expect("create project");
        let root = project.path().join(".agents/pm");
        let clock = "2026-01-02T00:00:00Z";
        ready_copy(&root, "demo", "2.0");
        std::fs::write(root.join("settings.json"), "{}").expect("write project settings");
        std::fs::create_dir(root.join("runtime")).expect("create observation directory");
        let install = root.join("extensions/.managed-extensions.json");
        let observations = root.join("runtime/extension-update-observations.json");
        let observed = json!({"name":"demo","installed_version":"1",
            "installed_updated_at":clock,"remote_version":"2.0.0","update_available":true,
            "checked_at":clock});
        let write_observations = |row: &Value| {
            std::fs::write(
                &observations,
                json!({"version":1,"observations":[row]}).to_string(),
            )
            .expect("write observation cache");
        };
        write_observations(&observed);
        let workspace = Workspace::discover(project.path()).expect("discover fixture project");
        let options = crate::ContextOptions::default();
        let context = || {
            workspace
                .context_with_global(&options, clock, None)
                .expect("render context")
        };
        // A successful observation cannot claim an update without an installed identity.
        assert_eq!(context()["extension_health"]["updates_available"], 0);
        let managed = |input: &str| {
            let npm = json!({"directory":"demo","name":"demo","scope":"project",
                "manifest_version":"1","manifest_entry":"index.js","capabilities":[],
                "installed_at":clock,"updated_at":clock,"source":{"kind":"npm",
                "input":input,"location":"demo","version":"1.0.0"}});
            let mut builtin = npm.clone();
            builtin["directory"] = json!("bundled");
            builtin["name"] = json!("bundled");
            builtin["scope"] = json!("global");
            builtin["source"]["kind"] = json!("builtin");
            std::fs::write(
                &install,
                json!({"version":1,"entries":[npm,builtin]}).to_string(),
            )
            .expect("write managed alias and bundled installation");
        };
        let approved = "@scope/demo@npm:original@^1.0";
        for (input, advertised) in [
            (approved, true),
            ("@scope/", false),
            ("@scope/@npm:original", false),
            ("@scope/demo@npm:./original", false),
        ] {
            managed(input);
            let result = context();
            let health = &result["extension_health"];
            assert_eq!(health["updates_available"], u8::from(advertised), "{input}");
            assert_eq!(
                health["packages"][0]["update"],
                if advertised {
                    json!("2.0.0")
                } else {
                    Value::Null
                },
                "{input}"
            );
        }
        managed(approved);
        assert_eq!(context()["extension_health"]["updates_available"], 1);
        for (field, invalid) in [
            ("checked_at", json!(false)),
            ("checked_at", json!("not a clock")),
            ("update_available", json!("yes")),
            ("installed_version", Value::Null),
            ("installed_updated_at", Value::Null),
        ] {
            let mut bad = observed.clone();
            bad[field] = invalid;
            write_observations(&bad);
            assert_eq!(
                context()["extension_health"]["updates_available"],
                0,
                "{field}"
            );
        }
        // Keep the installed extension visible while a non-regular cache is ignored.
        std::fs::remove_file(&observations).expect("remove regular observation cache");
        std::fs::create_dir(&observations).expect("replace cache with a directory");
        let context = workspace
            .context_with_global(&options, clock, None)
            .expect("render context");
        assert_eq!(context["extension_health"]["packages"][0]["status"], "ok");
        assert_eq!(context["extension_health"]["updates_available"], 0);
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
