use std::fs;
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use proptest::prelude::*;
use tempfile::TempDir;

use crate::item::decode_item;

use super::*;

#[cfg(windows)]
use crate::windows_fs;

#[cfg(windows)]
#[path = "windows_acl.rs"]
mod windows_acl;

const TS: &str = "2026-08-07T10:06:30.183Z";

/// Applies an update without the options that only the command line offers.
fn update_item(pm_root: &Path, request: UpdateItem) -> Result<MutationResult, PmRustError> {
    update_item_with_options(pm_root, pm_root, request, &UpdateOptions::default())
}

/// Closes an item with a request that the test does not need afterwards.
#[allow(clippy::needless_pass_by_value)]
fn close_item(
    pm_root: &Path,
    display_root: &Path,
    request: CloseItem,
) -> Result<MutationResult, PmRustError> {
    super::close_item(pm_root, display_root, &request)
}

thread_local! {
    /// Interposes a successor after acquisition and before fenced journal recovery.
    static BEFORE_FENCED_RECOVERY: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };

    /// Pauses one writer after it has read the item while holding its lease.
    static AFTER_ITEM_READ: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };

    /// Counts entries that actually reach the locator's live metadata boundary.
    pub(crate) static LOCATOR_METADATA_ENTRIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };

    /// Counts actual item lock acquisitions on this test thread.
    pub(super) static ITEM_LOCK_ATTEMPTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };

    /// Injects a failure only at the selected target's post-rename sync.
    #[cfg(unix)]
    pub(super) static FAIL_PARENT_SYNC: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };

    /// Simulates a busy publication gate after an ownership command obtains its session lease.
    static HOLD_PUBLICATION_GATE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };

    /// Simulates a successor lease after an ownership mutation commits.
    static REPLACE_SESSION_LEASE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };

    /// Holds a real item gate until the first contended publication attempt.
    static TRANSIENT_ITEM_GATE: std::cell::RefCell<Option<CleanupGate>> = const { std::cell::RefCell::new(None) };

    /// Holds a real gate until publication observes contention on this thread.
    static TRANSIENT_PUBLICATION_GATE: std::cell::RefCell<Option<CleanupGate>> = const { std::cell::RefCell::new(None) };

    /// Replaces the wall-clock publication retry budget on this thread.
    static PUBLICATION_RETRY: std::cell::RefCell<Option<Box<dyn FnMut() -> bool>>> = const { std::cell::RefCell::new(None) };
}

/// Interposes the recovery race only on the requesting thread.
pub(super) fn before_fenced_recovery() {
    if let Some(hook) = BEFORE_FENCED_RECOVERY.take() {
        hook();
    }
}

/// Runs the contention fixture only on the requesting thread.
pub(super) fn after_item_read() {
    if let Some(hook) = AFTER_ITEM_READ.take() {
        hook();
    }
}

/// Releases the test gate only after an acquisition attempt returns contention.
pub(super) fn release_session_publication_gate() {
    drop(TRANSIENT_PUBLICATION_GATE.take());
}

/// Injects the publication retry decision for the next gated publication.
pub(super) fn inject_publication_retry(retry: impl FnMut() -> bool + 'static) {
    PUBLICATION_RETRY.replace(Some(Box::new(retry)));
}

/// Takes the injected publication retry decision, if the next publication set one.
pub(super) fn take_publication_retry() -> Option<Box<dyn FnMut() -> bool>> {
    PUBLICATION_RETRY.take()
}

/// Releases the item gate after observing contention and the caller's retry budget.
pub(super) fn release_item_publication_gate(wait_ms: u64) {
    if let Some(gate) = TRANSIENT_ITEM_GATE.take() {
        assert_eq!(wait_ms, 2000);
        drop(gate);
    }
}

/// Changes the on-disk lease exactly once, immediately before the publication fence.
pub(super) fn replace_session_lease_before_publication(path: &Path) {
    if REPLACE_SESSION_LEASE.take() {
        assert!(
            fs::write(path, "successor lease").is_ok(),
            "could not replace the fixture's session lease"
        );
    }
}

/// Keeps a real cleanup gate held until the single instrumented publication ends.
pub(super) fn hold_session_publication_gate(locks: &Path, ttl: u64) -> Option<CleanupGate> {
    if !HOLD_PUBLICATION_GATE.take() {
        return None;
    }
    let gate = acquire_cleanup_gate(locks, "session-state", ttl);
    assert!(
        gate.is_ok(),
        "could not hold the fixture's session publication gate"
    );
    gate.ok()
}

/// Thousands of unrelated items must not require individual metadata probes.
#[test]
fn locator_metadata_work_depends_on_directories_and_targets()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    create_item(&pm_root, request())?;
    for index in 0..1000 {
        fs::write(
            pm_root.join(format!("tasks/unrelated-{index}.toon")),
            "unrelated damage",
        )?;
    }
    LOCATOR_METADATA_ENTRIES.set(0);
    assert_eq!(
        locate_item(&pm_root, "sample-unit")?.1.metadata.id,
        "sample-unit"
    );
    assert!(
        LOCATOR_METADATA_ENTRIES.get() < 20,
        "unrelated files reached live metadata checks"
    );
    LOCATOR_METADATA_ENTRIES.set(0);
    assert!(matches!(
        locate_item(&pm_root, "sample-missing"),
        Err(PmRustError::ItemNotFound { .. })
    ));
    assert!(LOCATOR_METADATA_ENTRIES.get() < 20);
    Ok(())
}

/// A type-lookup fallback must still ignore an unrelated regular file's payload.
#[test]
fn locator_fallback_keeps_the_filename_boundary() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    create_item(&pm_root, request())?;
    let tasks = pm_root.join("tasks");
    fs::write(tasks.join("unrelated.toon"), "invalid unrelated payload")?;
    let entry = crate::workspace::read_directory(&tasks)?
        .into_iter()
        .find(|entry| entry.file_name() == "unrelated.toon")
        .ok_or("missing unrelated fixture")?;
    let mut found = Vec::new();
    // Exercise the live fallback boundary directly: a filesystem without
    // cached entry types can deliver an unrelated regular file here.
    locate_item_entry(&entry, false, "sample-unit", "sample-unit.toon", &mut found)?;
    assert!(found.is_empty());
    assert_eq!(
        locate_item(&pm_root, "sample-unit")?.1.metadata.id,
        "sample-unit"
    );
    Ok(())
}

#[cfg(unix)]
type IncumbentReader = fn(&Path) -> std::io::Result<Vec<u8>>;

#[cfg(unix)]
std::thread_local! {
    /// Records successful real directory flushes on this test thread.
    pub(super) static SYNCED_PARENTS: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
    /// Injects an incumbent data read fault after real metadata has been observed.
    pub(super) static INCUMBENT_READ: std::cell::Cell<IncumbentReader> =
        const { std::cell::Cell::new(|path| fs::read(path)) };
}

#[cfg(target_os = "linux")]
std::thread_local! {
    /// Applies a real directory-removal race only on the requesting test thread.
    pub(super) static RECOVERY_SYNC_HOOK: std::cell::Cell<fn(&Path)> = const { std::cell::Cell::new(keep_recovery_directory) };
}

/// Leaves the real recovery directory in place for ordinary persistence tests.
#[cfg(target_os = "linux")]
fn keep_recovery_directory(_: &Path) {}

/// Retains the written audit while making its old containing directory unavailable.
#[cfg(target_os = "linux")]
fn retain_recovery_directory(directory: &Path) {
    assert!(fs::rename(directory, directory.with_extension("retained")).is_ok());
}

/// Lifecycle storage faults stop before mutation or retain a durable recovery journal.
#[test]
fn lifecycle_storage_faults_preserve_recovery_evidence() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    create_item(&pm_root, request())?;
    let mut mutation = OwnershipItem {
        id: "sample-unit".to_owned(),
        author: "unit-agent".to_owned(),
        timestamp: Some(TS.to_owned()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    let options = crate::OwnershipOptions::default();
    let settings_path = pm_root.join("settings.json");
    let item_path = pm_root.join("tasks/sample-unit.toon");
    let before = fs::read(&item_path)?;
    fs::write(&settings_path, "invalid")?;
    assert!(lifecycle_status(&pm_root, &mutation, &options, true).is_err());
    fs::write(&settings_path, "{}")?;
    mutation.id = "sample-absent".to_owned();
    assert!(lifecycle_status(&pm_root, &mutation, &options, true).is_err());
    mutation.id = "sample-unit".to_owned();
    fs::create_dir(pm_root.join("workflow-directory"))?;
    fs::write(
        &settings_path,
        r#"{"schema":{"files":{"workflows":"workflow-directory"}}}"#,
    )?;
    assert!(matches!(
        lifecycle_status(&pm_root, &mutation, &options, true),
        Err(PmRustError::Io { .. })
    ));
    assert_eq!(fs::read(&item_path)?, before);
    fs::write(&settings_path, "{}")?;
    let history = pm_root.join("history/sample-unit.jsonl");
    fs::remove_file(&history)?;
    fs::create_dir(&history)?;
    assert!(matches!(
        lifecycle_status(&pm_root, &mutation, &options, true),
        Err(PmRustError::Io { .. })
    ));
    assert_eq!(
        decode_item(&item_path, &fs::read_to_string(&item_path)?)?
            .metadata
            .status,
        "in_progress"
    );
    assert!(
        pm_root
            .join("runtime/transactions/update-sample-unit.json")
            .is_file()
    );
    Ok(())
}

/// Session publication failures never silently undo a completed ownership transaction.
#[test]
#[allow(
    clippy::too_many_lines,
    reason = "the fault and contention sequence shares one session fixture"
)]
fn ownership_session_faults_and_contention_preserve_durable_steps()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    create_item(&pm_root, request())?;
    let workspace = crate::Workspace::discover(&pm_root)?;
    let mut mutation = OwnershipItem {
        id: "sample-unit".to_owned(),
        author: "unit-agent".to_owned(),
        timestamp: Some(TS.to_owned()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    let options = crate::OwnershipOptions::default();
    let session = pm_root.join("runtime/session.json");
    fs::create_dir(&session)?;
    assert_eq!(
        workspace.claim_with_options(&mutation, &options)?.warnings,
        ["claim_semantic_attribution_unrecorded"]
    );
    assert_eq!(
        workspace.get("sample-unit")?.metadata.extra["assignee"],
        "unit-agent"
    );
    mutation.author = "other".to_owned();
    assert!(matches!(
        workspace.start_task(&mutation, &options),
        Err(PmRustError::OwnershipRefusal { .. })
    ));
    mutation.author = "unit-agent".to_owned();
    let release = workspace.release_with_options(&mutation, &options)?;
    assert_eq!(
        release.warnings,
        ["release_semantic_attribution_unrecorded"]
    );
    assert!(release.suggestions[0].contains("check and reconcile"));
    assert!(
        !workspace
            .get("sample-unit")?
            .metadata
            .extra
            .contains_key("assignee")
    );
    fs::remove_dir(&session)?;
    let initial_claim = workspace.claim_with_options(&mutation, &options)?;
    assert!(initial_claim.warnings.is_empty());
    let saved_session = fs::read(&session)?;
    let locks = locks(1_800);
    let guard = acquire_lock(&pm_root, "session-state", "other", &locks, false, 0)?;
    let called = std::cell::Cell::new(false);
    assert!(matches!(
        mutate_session_state(&pm_root, false, &mut |_| {
            called.set(true);
            Ok(())
        }),
        Err(PmRustError::LockConflict { .. })
    ));
    assert!(!called.get());
    create_item(
        &pm_root,
        CreateItem {
            id: "sample-contended".to_owned(),
            ..request()
        },
    )?;
    mutation.id = "sample-contended".to_owned();
    let claim = workspace.claim_with_options(&mutation, &options)?;
    assert_eq!(claim.warnings, ["claim_semantic_attribution_unrecorded"]);
    assert!(claim.suggestions[0].contains("(lock_conflict). Once the lock clears"));
    assert!(claim.suggestions[0].contains("pm gc --scope locks"));
    assert_eq!(
        workspace.get(&mutation.id)?.metadata.extra["assignee"],
        "unit-agent"
    );
    let history = fs::read_to_string(pm_root.join("history/sample-contended.jsonl"))?;
    let event: Value =
        crate::strict_json::from_str(history.lines().last().ok_or("claim history")?)?;
    assert_eq!(event["op"], "claim");
    assert_eq!(fs::read(&session)?, saved_session);
    let release = workspace.release_with_options(&mutation, &options)?;
    assert_eq!(
        release.warnings,
        ["release_semantic_attribution_unrecorded"]
    );
    assert!(release.suggestions[0].contains("The release of sample-contended is saved"));
    assert!(release.suggestions[0].contains("check the session's active-item attribution"));
    assert!(!release.suggestions[0].contains("retry"));
    assert_eq!(fs::read(&session)?, saved_session);
    assert!(
        !workspace
            .get(&mutation.id)?
            .metadata
            .extra
            .contains_key("assignee")
    );
    drop(guard);
    mutate_session_state(&pm_root, false, &mut |state| {
        state.insert("marker".to_owned(), serde_json::json!("published"));
        Ok(())
    })?;
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&session)?)?["marker"],
        "published"
    );
    fs::create_dir(pm_root.join("locks/sample-contended.lock"))?;
    assert!(matches!(
        ownership_lock_refusal(&pm_root, &mutation.id, 0),
        PmRustError::Io { .. }
    ));
    Ok(())
}

/// A busy cleanup gate prevents ownership from committing a prepared change.
#[test]
fn ownership_gate_contention_preserves_item_and_history() -> Result<(), Box<dyn std::error::Error>>
{
    let (_directory, pm_root) = root("{}")?;
    create_item(&pm_root, request())?;
    let item = pm_root.join("tasks/sample-unit.toon");
    let history = pm_root.join("history/sample-unit.jsonl");
    let before = (fs::read(&item)?, fs::read(&history)?);
    let operation = OwnershipItem {
        id: "sample-unit".to_owned(),
        author: "unit-agent".to_owned(),
        timestamp: Some(TS.to_owned()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    let mut gate = None;
    let result = ownership_item_with_options(
        &pm_root,
        &operation,
        crate::ownership::OwnershipAction::Claim,
        &crate::OwnershipOptions::default(),
        &mut || {
            gate = Some(acquire_cleanup_gate(
                &pm_root.join("locks"),
                &operation.id,
                1800,
            )?);
            Ok(())
        },
        &mut |_, _| {},
    );
    assert!(matches!(result, Err(PmRustError::LockConflict { id }) if id == operation.id));
    assert_eq!((fs::read(&item)?, fs::read(&history)?), before);
    assert!(!pm_root.join("runtime/session.json").exists());
    drop(gate);
    Ok(())
}

/// A claim can publish attribution when the item uses the session lock's name.
#[test]
fn session_named_item_reuses_its_attribution_gate() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(r#"{"id_prefix":"session-"}"#)?;
    let workspace = crate::Workspace::discover(&pm_root)?;
    workspace.create(CreateItem {
        id: "session-state".to_owned(),
        ..request()
    })?;
    let ownership = OwnershipItem {
        id: "session-state".to_owned(),
        author: "unit-agent".to_owned(),
        timestamp: Some(TS.to_owned()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    assert!(workspace.claim(&ownership)?.warnings.is_empty());
    let session = pm_root.join("runtime/session.json");
    let state: Value = crate::strict_json::from_slice(&fs::read(&session)?)?;
    let attribution = state["semantic_attribution"]
        .as_object()
        .ok_or("session attribution")?;
    assert_eq!(attribution.len(), 1);
    assert_eq!(
        attribution.values().next().ok_or("session workset")?["active_item_ids"],
        serde_json::json!(["session-state"])
    );
    assert!(workspace.release(&ownership)?.warnings.is_empty());
    assert_eq!(
        crate::strict_json::from_slice::<Value>(&fs::read(&session)?)?,
        serde_json::json!({})
    );
    assert!(!pm_root.join("locks/session-state.lock").exists());

    let legacy_id = "Session-State";
    let original_path = pm_root.join("tasks/session-state.toon");
    let legacy_path = pm_root.join("tasks/Session-State.toon");
    let serialized = fs::read_to_string(&original_path)?;
    fs::remove_file(original_path)?;
    fs::write(legacy_path, serialized.replace("session-state", legacy_id))?;
    let ownership = OwnershipItem {
        id: legacy_id.to_owned(),
        ..ownership
    };
    assert!(workspace.claim(&ownership)?.warnings.is_empty());
    let state: Value = crate::strict_json::from_slice(&fs::read(&session)?)?;
    assert_eq!(
        state["semantic_attribution"]
            .as_object()
            .and_then(|values| values.values().next())
            .ok_or("legacy session workset")?["active_item_ids"],
        serde_json::json!([legacy_id])
    );
    assert!(workspace.release(&ownership)?.warnings.is_empty());
    Ok(())
}

/// Gate reuse follows the inode even when an alternate spelling resolves through an alias.
#[cfg(unix)]
#[test]
fn session_gate_identity_distinguishes_aliases_from_distinct_paths()
-> Result<(), Box<dyn std::error::Error>> {
    let (_temp, pm_root) = root("{}")?;
    let locks = pm_root.join("locks");
    fs::create_dir(&locks)?;
    let item = acquire_cleanup_gate(&locks, "Session-State", 1800)?;
    let session = locks.join("session-state.lock.stale-cleanup");
    if session.exists() {
        assert!(item.protects_session_state());
        return Ok(());
    }
    {
        let _session = acquire_cleanup_gate(&locks, "session-state", 1800)?;
        assert!(!item.protects_session_state());
    }
    std::os::unix::fs::symlink(&item.path, &session)?;
    assert!(item.protects_session_state());
    Ok(())
}

fn root(settings: &str) -> Result<(TempDir, PathBuf), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let pm_root = directory.path().join(".agents/pm");
    fs::create_dir_all(&pm_root)?;
    fs::write(pm_root.join("settings.json"), settings)?;
    Ok((directory, pm_root))
}

fn request() -> CreateItem {
    CreateItem {
        id: "sample-unit".to_owned(),
        title: "Unit create".to_owned(),
        description: String::new(),
        item_type: "Task".to_owned(),
        status: "open".to_owned(),
        priority: 2,
        tags: Vec::new(),
        body: String::new(),
        author: "unit-agent".to_owned(),
        timestamp: Some(TS.to_owned()),
        message: None,
        provenance_role: None,
        force_stale_lock: false,
    }
}

fn settings(prefix: &str, format: &str, ttl: u64) -> String {
    format!(
        r#"{{"id_prefix":"{prefix}","item_format":"{format}","locks":{{"ttl_seconds":{ttl}}}}}"#
    )
}

type CompletedTransaction = (TempDir, PathBuf, String, String, MutationJournal);
/// Builds strict-governance mutation settings without a wait budget for
/// deterministic unit tests, so a requested force decides stale reclamation.
fn locks(ttl_seconds: u64) -> MutationSettings {
    MutationSettings {
        id_prefix: "sample-".to_owned(),
        item_format: default_item_format(),
        locks: LockSettings {
            ttl_seconds,
            wait_ms: 0,
        },
        governance: OwnershipGovernance {
            preset: "strict".to_owned(),
            ..OwnershipGovernance::default()
        },
        mutation_guard: None,
    }
}

#[test]
fn serde_defaults_match_the_supported_create_and_settings_contract()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(type_folder("Plan"), Some("plans"));
    assert!(matches!(
        normalize_encoded_item(Err(ToonError::SerializationError(
            "injected encoder failure".to_owned()
        ))),
        Err(PmRustError::ItemEncoding { reason }) if reason.contains("injected encoder failure")
    ));
    assert!(matches!(
        normalize_item_bytes("title: \"unterminated\n"),
        Err(PmRustError::ItemEncoding { reason }) if reason.contains("unterminated")
    ));
    let mut reserved = request();
    reserved.title = "true".to_owned();
    let (_reserved_directory, reserved_root) = root(&settings("sample-", "toon", 1_800))?;
    let document = create_item(&reserved_root, reserved)?.item;
    assert!(canonical_item_bytes(&document)?.contains("title: \"true\"\n"));
    assert!(canonical_item_bytes(&document)?.contains("tags: []\n"));
    let mut ambiguous_tags = document.clone();
    ambiguous_tags.metadata.tags = ["0", "1.2", "0.", "1.", "false", "null", "true"]
        .map(str::to_owned)
        .to_vec();
    assert_eq!(
        decode_item(
            Path::new("ambiguous-tags.toon"),
            &canonical_item_bytes(&ambiguous_tags)?
        )?,
        ambiguous_tags
    );
    let mut ambiguous_body = document.clone();
    ambiguous_body.body = "0".to_owned();
    assert_eq!(
        decode_item(
            Path::new("ambiguous-body.toon"),
            &canonical_item_bytes(&ambiguous_body)?
        )?,
        ambiguous_body
    );
    let parsed: CreateItem = serde_json::from_str(
        r#"{"id":"sample-default","title":"Defaults","type":"Task","author":"agent"}"#,
    )?;
    assert_eq!(parsed.status, "open");
    assert_eq!(parsed.priority, 2);
    assert_eq!(parsed.description, "");
    assert_eq!(parsed.tags, Vec::<String>::new());
    assert_eq!(parsed.body, "");
    assert!(parsed.timestamp.is_none());
    assert!(parsed.message.is_none());
    assert!(!parsed.force_stale_lock);
    let settings: MutationSettings = serde_json::from_str("{}")?;
    assert_eq!(settings.id_prefix, "");
    assert_eq!(settings.item_format, "toon");
    assert_eq!(settings.locks.ttl_seconds, 1_800);
    let (_directory, pm_root) = root("{}")?;
    let mut created = request();
    created.id = "sample-parented".to_owned();
    let mut item = create_item(&pm_root, created)?.item;
    item.metadata.parent = Some("sample-parent".to_owned());
    let ordered = OrderedDocument::from_document(&item);
    assert_eq!(
        ordered.get("parent"),
        Some(&Value::String("sample-parent".to_owned()))
    );
    Ok(())
}

#[test]
/// Covers `now_iso` and `serialize_portable_path` in the unit-test binary.
///
/// The unit tests always provide an explicit timestamp and never serialize
/// a `CreateResult`, so `now_iso` and `serialize_portable_path` have a
/// zero-count instantiation in this binary. Creating an item without a
/// timestamp exercises `now_iso`, and serializing the result exercises
/// `serialize_portable_path`.
fn now_iso_and_serialize_portable_path_are_covered_in_the_unit_binary()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    let mut no_ts = request();
    no_ts.timestamp = None;
    let result = create_item(&pm_root, no_ts)?;
    // Serializing the result exercises `serialize_portable_path`.
    let serialized = serde_json::to_string(&result)?;
    assert!(serialized.contains("sample-unit"));
    // The item must have a non-empty, UTC-suffixed created_at from `now_iso`.
    assert!(result.item.metadata.created_at.ends_with('Z'));
    Ok(())
}

#[test]
fn validation_rejects_every_unsupported_request_shape() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&settings("sample-", "toon", 1_800))?;
    let mut cases = Vec::new();
    for id in [
        "",
        "-leading",
        "trailing-",
        "sample_UPPER",
        "../escape",
        "other-id",
    ] {
        let mut candidate = request();
        candidate.id = id.to_owned();
        cases.push(candidate);
    }
    for field in ["title", "type", "status", "author"] {
        let mut candidate = request();
        match field {
            "title" => candidate.title = "  ".to_owned(),
            "type" => candidate.item_type = String::new(),
            "status" => candidate.status = String::new(),
            "author" => candidate.author = String::new(),
            _ => unreachable!(),
        }
        cases.push(candidate);
    }
    let mut priority = request();
    priority.priority = 5;
    cases.push(priority);
    let mut custom_type = request();
    custom_type.item_type = "Custom".to_owned();
    cases.push(custom_type);
    let mut timestamp = request();
    timestamp.timestamp = Some("not-a-timestamp".to_owned());
    cases.push(timestamp);
    let mut empty_timestamp = request();
    empty_timestamp.timestamp = Some(String::new());
    cases.push(empty_timestamp);
    let mut malformed_utc_timestamp = request();
    malformed_utc_timestamp.timestamp = Some("2026-08-07T10:06:30Z-not-validZ".to_owned());
    cases.push(malformed_utc_timestamp);
    for candidate in cases {
        assert!(matches!(
            create_item(&pm_root, candidate),
            Err(PmRustError::InvalidCreateRequest { .. })
        ));
    }
    let (_directory, markdown_root) = root(&settings("sample-", "json_markdown", 1_800))?;
    assert!(matches!(
        create_item(&markdown_root, request()),
        Err(PmRustError::InvalidCreateRequest { .. })
    ));
    let (_directory, no_prefix_root) = root("{}")?;
    let mut no_prefix = request();
    no_prefix.id = "independent1".to_owned();
    no_prefix.author = "unknown".to_owned();
    assert_eq!(
        create_item(&no_prefix_root, no_prefix)?.item.metadata.id,
        "independent1"
    );
    Ok(())
}

/// A publication gate excludes contenders before initialization and permits abandoned recovery.
#[test]
fn initialization_gate_protects_a_lock_before_its_payload_is_published()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&settings("sample-", "toon", 1_800))?;
    fs::create_dir_all(pm_root.join("locks"))?;
    let gate = pm_root.join("locks/sample-initializing.lock.stale-cleanup");
    fs::create_dir(&gate)?;
    let lock_settings = locks(1_800);
    assert!(matches!(
        acquire_lock(
            &pm_root,
            "sample-initializing",
            "contender",
            &lock_settings,
            true,
            lock_settings.locks.wait_ms,
        ),
        Err(PmRustError::LockConflict { .. })
    ));
    assert!(!pm_root.join("locks/sample-initializing.lock").exists());
    fs::remove_dir(&gate)?;
    let guard = acquire_lock(
        &pm_root,
        "sample-initializing",
        "initializer",
        &lock_settings,
        true,
        lock_settings.locks.wait_ms,
    )?;
    assert!(matches!(
        acquire_lock(
            &pm_root,
            "sample-initializing",
            "contender",
            &lock_settings,
            true,
            lock_settings.locks.wait_ms,
        ),
        Err(PmRustError::LockConflict { .. })
    ));
    drop(guard);
    fs::create_dir(&gate)?;
    thread::sleep(Duration::from_millis(2));
    drop(acquire_lock(
        &pm_root,
        "sample-initializing",
        "recovered",
        &locks(0),
        true,
        0,
    )?);
    assert!(!gate.exists());
    assert!(matches!(
        acquire_lock_attempt(
            &pm_root,
            "invalid\0id",
            "fixture",
            1_800,
            LockReclaim::Forced,
            TS
        ),
        Err(PmRustError::Io { .. })
    ));
    #[cfg(any(unix, windows))]
    {
        // Canonicalization supplies a verbatim Windows path, so only the
        // component limit applies: the lease fits, but the longer gate does not.
        let long_root = pm_root.canonicalize()?;
        let long_id = "x".repeat(237);
        let gate_path = long_root
            .join("locks")
            .join(format!("{long_id}.lock.stale-cleanup"));
        assert!(matches!(
            acquire_lock_attempt(&long_root, &long_id, "fixture", 1_800, LockReclaim::Forced, TS),
            Err(PmRustError::Io { path, .. }) if path == gate_path
        ));
        assert!(
            long_root
                .join("locks")
                .join(format!("{long_id}.lock.gate-lease"))
                .is_file()
        );
    }
    Ok(())
}

/// Fresh gates need a verified dead owner; live, unknown and nonempty gates stay intact.
#[cfg(target_os = "linux")]
#[test]
fn fresh_initialization_gate_requires_confirmed_death_and_an_empty_unchanged_gate()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    let guard = acquire_lock(
        &pm_root,
        "sample-crash",
        "original",
        &locks(1_800),
        false,
        0,
    )?;
    let path = pm_root.join("locks/sample-crash.lock");
    let mut owner: Value = serde_json::from_str(&fs::read_to_string(&path)?)?;
    drop(guard);
    let gate = pm_root.join("locks/sample-crash.lock.stale-cleanup");
    fs::create_dir(&gate)?;
    for raw in [
        "{".to_owned(),
        "{}".to_owned(),
        serde_json::to_string(&owner)?,
    ] {
        fs::write(&path, &raw)?;
        assert!(matches!(
            acquire_lock_attempt(
                &pm_root,
                "sample-crash",
                "successor",
                1_800,
                LockReclaim::Guarded,
                TS
            ),
            Err(PmRustError::LockConflict { .. })
        ));
        assert_eq!(fs::read_to_string(&path)?, raw);
        assert!(gate.is_dir());
    }
    owner["process_start_identity"] = serde_json::json!("0");
    let raw = serde_json::to_string(&owner)?;
    fs::write(&path, &raw)?;
    let evidence = gate.join("owner.json");
    fs::write(&evidence, "foreign owner evidence")?;
    assert!(matches!(
        acquire_lock_attempt(
            &pm_root,
            "sample-crash",
            "successor",
            1_800,
            LockReclaim::Guarded,
            TS
        ),
        Err(PmRustError::LockConflict { .. })
    ));
    assert_eq!(fs::read_to_string(&path)?, raw);
    assert_eq!(fs::read_to_string(&evidence)?, "foreign owner evidence");
    fs::remove_file(&evidence)?;
    let lease = File::options()
        .read(true)
        .write(true)
        .open(gate.with_extension("gate-lease"))?;
    lease.try_lock()?;
    assert!(matches!(
        acquire_lock_attempt(
            &pm_root,
            "sample-crash",
            "successor",
            1_800,
            LockReclaim::Guarded,
            TS
        ),
        Err(PmRustError::LockConflict { .. })
    ));
    assert_eq!(fs::read_to_string(&path)?, raw);
    drop(GateLease(lease));
    let guard = acquire_lock_attempt(
        &pm_root,
        "sample-crash",
        "successor",
        1_800,
        LockReclaim::Guarded,
        TS,
    )?;
    assert!(!gate.exists());
    let current: Value = serde_json::from_str(&fs::read_to_string(&path)?)?;
    assert_eq!(current["owner"], "successor");
    let receipts =
        fs::read_dir(pm_root.join("locks/recoveries"))?.collect::<Result<Vec<_>, _>>()?;
    assert_eq!(receipts.len(), 1);
    let receipt: Value = serde_json::from_slice(&fs::read(receipts[0].path())?)?;
    assert_eq!(receipt["event"], "owner_dead_recovery_attempt");
    assert_eq!(receipt["lock"], owner);
    drop(guard);
    Ok(())
}

/// A paused stale observer cannot reclaim the gate installed by another writer.
#[test]
fn stale_gate_reclamation_preserves_a_concurrent_replacement()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    fs::create_dir_all(pm_root.join("locks"))?;
    let gate = pm_root.join("locks/sample-race.lock.stale-cleanup");
    fs::create_dir(&gate)?;
    thread::sleep(Duration::from_millis(2));
    let observed = GateObservation::read(&gate)?;
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (finish_tx, finish_rx) = std::sync::mpsc::channel();
    thread::scope(|scope| -> Result<(), Box<dyn std::error::Error>> {
        let writer_gate = &gate;
        let replacement = scope.spawn(move || -> std::io::Result<()> {
            // Keep the old inode allocated so identity cannot be reused.
            fs::rename(writer_gate, writer_gate.with_extension("old"))?;
            fs::create_dir(writer_gate)?;
            #[cfg(windows)]
            {
                let status = std::process::Command::new("powershell.exe")
                    .args([
                        "-NoProfile", "-NonInteractive", "-Command",
                        "[IO.Directory]::SetCreationTimeUtc($env:PM_TEST_GATE_CURRENT, [IO.Directory]::GetCreationTimeUtc($env:PM_TEST_GATE_OLD))",
                    ])
                    .env("PM_TEST_GATE_CURRENT", writer_gate)
                    .env("PM_TEST_GATE_OLD", writer_gate.with_extension("old"))
                    .status()?;
                assert!(status.success(), "could not set the replacement creation time");
            }
            ready_tx.send(()).map_err(std::io::Error::other)?;
            finish_rx.recv().map_err(std::io::Error::other)?;
            assert!(
                writer_gate.is_dir(),
                "stale observer deleted the fresh owner's gate"
            );
            Ok(())
        });
        ready_rx.recv()?;
        #[cfg(windows)]
        assert_eq!(
            observed.metadata.created()?,
            GateObservation::read(&gate)?.metadata.created()?
        );
        let reclaimed = reclaim_stale_gate(&gate, Some(&observed));
        finish_tx.send(())?;
        assert!(
            reclaimed.is_err(),
            "stale observer reclaimed a replacement gate"
        );
        replacement
            .join()
            .map_err(|_| "replacement writer panicked")??;
        Ok(())
    })?;
    // Missing identities and a kernel lease held by another writer fail closed.
    assert!(reclaim_stale_gate(&gate, None).is_err());
    let lease = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(gate.with_extension("gate-lease"))?;
    lease.try_lock()?;
    assert!(matches!(
        acquire_lock_attempt(
            &pm_root,
            "sample-race",
            "contender",
            0,
            LockReclaim::Forced,
            TS
        ),
        Err(PmRustError::LockConflict { .. })
    ));
    assert!(gate.is_dir());
    // A child forked by another thread may inherit this open file description
    // until exec. Explicit unlock must free the lease while that clone lives.
    let inherited = lease.try_clone()?;
    drop(GateLease(lease));
    drop(acquire_lock_attempt(
        &pm_root,
        "sample-race",
        "successor",
        0,
        LockReclaim::Forced,
        TS,
    )?);
    drop(inherited);
    fs::create_dir(&gate)?;
    // A nonempty gate can contain another runtime's ownership evidence.
    fs::write(gate.join("retained"), "evidence")?;
    assert!(reclaim_stale_gate(&gate, Some(&GateObservation::read(&gate)?)).is_err());
    assert_eq!(fs::read_to_string(gate.join("retained"))?, "evidence");
    let not_directory = pm_root.join("locks/not-a-directory");
    fs::write(&not_directory, "retained")?;
    assert!(
        reclaim_stale_gate(
            &not_directory,
            Some(&GateObservation::read(&not_directory)?)
        )
        .is_err()
    );
    assert_eq!(fs::read_to_string(&not_directory)?, "retained");
    assert!(GateObservation::read(&pm_root.join("missing-gate")).is_err());
    Ok(())
}

#[test]
fn lock_conflicts_and_forced_stale_cleanup_preserve_the_current_owner()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&settings("sample-", "toon", 1_800))?;
    let first = acquire_lock(&pm_root, "sample-unit", "first", &locks(1_800), false, 0)?;
    let lock_path = pm_root.join("locks/sample-unit.lock");
    // A fresh receipt stays with its holder with and without force; the lock
    // file's modification time never decides.
    let lock_file = File::options().write(true).open(&lock_path)?;
    lock_file.set_times(
        fs::FileTimes::new().set_modified(SystemTime::now() + Duration::from_secs(60)),
    )?;
    assert!(matches!(
        acquire_lock(&pm_root, "sample-unit", "second", &locks(1_800), false, 0,),
        Err(PmRustError::LockConflict { .. })
    ));
    assert!(matches!(
        acquire_lock(&pm_root, "sample-unit", "second", &locks(1_800), true, 0,),
        Err(PmRustError::LockConflict { .. })
    ));
    fs::write(
        &lock_path,
        r#"{"id":"sample-unit","pid":1,"owner":"first","created_at":"2020-01-01T00:00:00.000Z","ttl_seconds":1800,"token":"stale"}"#,
    )?;
    let second = acquire_lock(&pm_root, "sample-unit", "second", &locks(1_800), true, 0)?;
    drop(first);
    assert!(pm_root.join("locks/sample-unit.lock").exists());
    drop(second);
    assert!(!pm_root.join("locks/sample-unit.lock").exists());

    let gated_lock = pm_root.join("locks/sample-gated.lock");
    fs::write(&gated_lock, "foreign")?;
    File::options()
        .write(true)
        .open(&gated_lock)?
        .set_times(fs::FileTimes::new().set_modified(UNIX_EPOCH))?;
    let gate = pm_root.join("locks/sample-gated.lock.stale-cleanup");
    fs::create_dir(&gate)?;
    thread::sleep(Duration::from_millis(2));
    assert!(matches!(
        acquire_lock(&pm_root, "sample-gated", "third", &locks(1_800), true, 0,),
        Err(PmRustError::LockConflict { .. })
    ));
    let recovered_gate = acquire_lock(&pm_root, "sample-gated", "third", &locks(0), true, 0)?;
    assert!(!gate.exists());
    drop(recovered_gate);

    let blocked_lock = pm_root.join("locks/sample-blocked-gate.lock");
    fs::write(&blocked_lock, "foreign")?;
    let blocked_gate = pm_root.join("locks/sample-blocked-gate.lock.stale-cleanup");
    fs::create_dir(&blocked_gate)?;
    fs::write(blocked_gate.join("active-owner"), "present")?;
    thread::sleep(Duration::from_millis(2));
    assert!(matches!(
        acquire_lock(&pm_root, "sample-blocked-gate", "third", &locks(0), true, 0,),
        Err(PmRustError::LockConflict { .. })
    ));
    let directory_lock = pm_root.join("locks/sample-directory.lock");
    fs::create_dir(&directory_lock)?;
    assert!(matches!(
        acquire_lock(&pm_root, "sample-directory", "third", &locks(0), true, 0,),
        Err(PmRustError::Io { .. })
    ));
    #[cfg(unix)]
    {
        let oversized_id = "x".repeat(300);
        assert!(matches!(
            acquire_lock(&pm_root, &oversized_id, "third", &locks(0), true, 0,),
            Err(PmRustError::Io { .. })
        ));
    }
    Ok(())
}

fn completed_transaction() -> Result<CompletedTransaction, Box<dyn std::error::Error>> {
    let (directory, pm_root) = root(&settings("sample-", "toon", 1_800))?;
    create_item(&pm_root, request())?;
    let item = fs::read_to_string(pm_root.join("tasks/sample-unit.toon"))?;
    let history = fs::read_to_string(pm_root.join("history/sample-unit.jsonl"))?;
    let journal = MutationJournal {
        version: 1,
        id: "sample-unit".to_owned(),
        item_type: "Task".to_owned(),
        item_bytes: item.clone(),
        history_bytes: history.clone(),
        before_item_hash: EMPTY_DOCUMENT_HASH.to_owned(),
    };
    Ok((directory, pm_root, item, history, journal))
}

fn write_journal(
    pm_root: &Path,
    journal: &MutationJournal,
) -> Result<(), Box<dyn std::error::Error>> {
    let path = pm_root.join("runtime/transactions/create-sample-unit.json");
    fs::create_dir_all(path.parent().ok_or("journal parent")?)?;
    fs::write(path, serde_json::to_string_pretty(journal)?)?;
    Ok(())
}

#[test]
fn recovery_completes_or_rolls_back_every_durable_presence_state()
-> Result<(), Box<dyn std::error::Error>> {
    for (keep_item, keep_history) in [(false, false), (true, false), (false, true), (true, true)] {
        let (_directory, pm_root, item, history, journal) = completed_transaction()?;
        if !keep_item {
            fs::remove_file(pm_root.join("tasks/sample-unit.toon"))?;
        }
        if !keep_history {
            fs::remove_file(pm_root.join("history/sample-unit.jsonl"))?;
        }
        write_journal(&pm_root, &journal)?;
        recover(&pm_root, "sample-unit")?;
        assert!(
            !pm_root
                .join("runtime/transactions/create-sample-unit.json")
                .exists()
        );
        // Retrying recovery after journal cleanup is a no-op for every state.
        recover(&pm_root, "sample-unit")?;
        if keep_item || keep_history {
            assert_eq!(
                fs::read_to_string(pm_root.join("tasks/sample-unit.toon"))?,
                item
            );
            assert_eq!(
                fs::read_to_string(pm_root.join("history/sample-unit.jsonl"))?,
                history
            );
        } else {
            assert!(!pm_root.join("tasks/sample-unit.toon").exists());
            assert!(!pm_root.join("history/sample-unit.jsonl").exists());
        }
    }
    Ok(())
}

#[test]
fn recovery_refuses_invalid_mismatched_and_unsupported_journals()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root, _item, _history, mut journal) = completed_transaction()?;
    write_journal(&pm_root, &journal)?;
    fs::write(pm_root.join("tasks/sample-unit.toon"), "foreign")?;
    assert!(matches!(
        recover(&pm_root, "sample-unit"),
        Err(PmRustError::RecoveryConflict { .. })
    ));

    let (_directory, history_root, _item, _history, history_journal) = completed_transaction()?;
    write_journal(&history_root, &history_journal)?;
    fs::write(
        history_root.join("history/sample-unit.jsonl"),
        "foreign history",
    )?;
    assert!(matches!(
        recover(&history_root, "sample-unit"),
        Err(PmRustError::RecoveryConflict { .. })
    ));

    let (_directory, item_read_root, _item, _history, item_read_journal) = completed_transaction()?;
    write_journal(&item_read_root, &item_read_journal)?;
    fs::remove_file(item_read_root.join("tasks/sample-unit.toon"))?;
    fs::create_dir(item_read_root.join("tasks/sample-unit.toon"))?;
    assert!(matches!(
        recover(&item_read_root, "sample-unit"),
        Err(PmRustError::Io { .. })
    ));

    let (_directory, history_read_root, _item, _history, history_read_journal) =
        completed_transaction()?;
    write_journal(&history_read_root, &history_read_journal)?;
    fs::remove_file(history_read_root.join("history/sample-unit.jsonl"))?;
    fs::create_dir(history_read_root.join("history/sample-unit.jsonl"))?;
    assert!(matches!(
        recover(&history_read_root, "sample-unit"),
        Err(PmRustError::Io { .. })
    ));

    fs::write(
        pm_root.join("runtime/transactions/create-sample-unit.json"),
        "not json",
    )?;
    assert!(matches!(
        recover(&pm_root, "sample-unit"),
        Err(PmRustError::RecoveryConflict { .. })
    ));
    journal.version = 2;
    write_journal(&pm_root, &journal)?;
    assert!(matches!(
        recover(&pm_root, "sample-unit"),
        Err(PmRustError::RecoveryConflict { .. })
    ));
    journal.version = 1;
    journal.id = "sample-other".to_owned();
    write_journal(&pm_root, &journal)?;
    assert!(matches!(
        recover(&pm_root, "sample-unit"),
        Err(PmRustError::RecoveryConflict { .. })
    ));
    journal.id = "sample-unit".to_owned();
    journal.item_type = "Custom".to_owned();
    write_journal(&pm_root, &journal)?;
    assert!(matches!(
        recover(&pm_root, "sample-unit"),
        Err(PmRustError::RecoveryConflict { .. })
    ));
    fs::remove_file(pm_root.join("runtime/transactions/create-sample-unit.json"))?;
    fs::create_dir(pm_root.join("runtime/transactions/create-sample-unit.json"))?;
    assert!(matches!(
        recover(&pm_root, "sample-unit"),
        Err(PmRustError::Io { .. })
    ));
    Ok(())
}

#[test]
fn recovery_surfaces_failures_while_restoring_either_half() -> Result<(), Box<dyn std::error::Error>>
{
    let (_directory, history_root, _item, _history, history_journal) = completed_transaction()?;
    write_journal(&history_root, &history_journal)?;
    fs::remove_file(history_root.join("history/sample-unit.jsonl"))?;
    fs::remove_dir(history_root.join("history"))?;
    fs::write(history_root.join("history"), "blocks restoration")?;
    assert!(matches!(
        recover(&history_root, "sample-unit"),
        Err(PmRustError::Io { .. })
    ));

    let (_directory, item_root, _item, _history, item_journal) = completed_transaction()?;
    write_journal(&item_root, &item_journal)?;
    fs::remove_file(item_root.join("tasks/sample-unit.toon"))?;
    fs::remove_dir(item_root.join("tasks"))?;
    fs::write(item_root.join("tasks"), "blocks restoration")?;
    assert!(matches!(
        recover(&item_root, "sample-unit"),
        Err(PmRustError::Io { .. })
    ));
    Ok(())
}

#[test]
fn missing_and_invalid_settings_return_typed_errors() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let pm_root = directory.path().join(".agents/pm");
    fs::create_dir_all(&pm_root)?;
    assert!(matches!(
        create_item(&pm_root, request()),
        Err(PmRustError::Io { .. })
    ));
    fs::write(pm_root.join("settings.json"), "not json")?;
    assert!(matches!(
        create_item(&pm_root, request()),
        Err(PmRustError::InvalidCreateRequest { .. })
    ));
    fs::write(pm_root.join("settings.json"), "null")?;
    assert!(matches!(
        create_item(&pm_root, request()),
        Err(PmRustError::InvalidCreateRequest { .. })
    ));
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn filesystem_failures_are_typed_and_atomic_temps_are_cleaned()
-> Result<(), Box<dyn std::error::Error>> {
    assert!(matches!(
        atomic_write(Path::new("/"), "value"),
        Err(PmRustError::InvalidCreateRequest { .. })
    ));
    let directory = tempfile::tempdir()?;
    let blocker = directory.path().join("blocker");
    fs::write(&blocker, "file")?;
    assert!(matches!(
        atomic_write(&blocker.join("target"), "value"),
        Err(PmRustError::Io { .. })
    ));
    let target_directory = directory.path().join("target-directory");
    fs::create_dir(&target_directory)?;
    assert!(matches!(
        atomic_write(&target_directory, "value"),
        Err(PmRustError::Io { .. })
    ));
    assert!(matches!(
        remove_file(&target_directory),
        Err(PmRustError::Io { .. })
    ));
    let occupied_temporary = directory.path().join("occupied.tmp");
    fs::write(&occupied_temporary, "occupied")?;
    assert!(matches!(
        atomic_write_with_temporary(
            &directory.path().join("unused-target"),
            &occupied_temporary,
            "value"
        ),
        Err(PmRustError::Io { .. })
    ));
    let read_only_temporary = directory.path().join("read-only.tmp");
    fs::write(&read_only_temporary, "original")?;
    let read_only = File::open(&read_only_temporary)?;
    assert!(matches!(
        commit_temporary(
            read_only,
            &read_only_temporary,
            &directory.path().join("unused-write-target"),
            "value"
        ),
        Err(PmRustError::Io { .. })
    ));
    assert_eq!(
        fs::read_dir(directory.path())?
            .filter_map(Result::ok)
            .filter(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                name.starts_with('.') && name.ends_with(".tmp")
            })
            .count(),
        0
    );
    assert!(matches!(
        read_optional(directory.path()),
        Err(PmRustError::Io { .. })
    ));

    let pm_root = directory.path().join("pm-root");
    fs::create_dir_all(&pm_root)?;
    fs::write(pm_root.join("locks"), "not a directory")?;
    assert!(matches!(
        acquire_lock(&pm_root, "sample-lock", "agent", &locks(1_800), false, 0,),
        Err(PmRustError::Io { .. })
    ));

    let lock_root = directory.path().join("lock-root");
    fs::create_dir_all(&lock_root)?;
    let lock_path = lock_root.join("existing.lock");
    fs::write(&lock_path, "existing")?;
    assert!(matches!(
        create_lock_file(&lock_path, "replacement", "sample-lock"),
        Err(PmRustError::LockConflict { .. })
    ));
    let incumbent = observe_incumbent(&lock_path)?;
    fs::write(&lock_path, "different")?;
    assert!(matches!(
        remove_incumbent(&lock_path, "sample-lock", &incumbent),
        Err(PmRustError::LockConflict { .. })
    ));
    fs::remove_file(&lock_path)?;
    assert!(matches!(
        remove_incumbent(&lock_path, "sample-lock", &incumbent),
        Err(PmRustError::LockConflict { .. })
    ));
    let read_only_lock_path = lock_root.join("read-only.lock");
    fs::write(&read_only_lock_path, "")?;
    let read_only_lock = File::open(&read_only_lock_path)?;
    assert!(matches!(
        write_lock_file(read_only_lock, &read_only_lock_path, "payload"),
        Err(PmRustError::Io { .. })
    ));
    let missing_guard = ItemLock {
        path: lock_root.join("missing.lock"),
        raw: "missing".to_owned(),
        observed: None,
        wait_ms: 0,
    };
    drop(missing_guard);
    Ok(())
}

#[test]
fn atomic_publication_never_replaces_existing_bytes() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let existing_target = directory.path().join("existing-target");
    fs::write(&existing_target, "foreign bytes")?;
    assert!(matches!(
        atomic_write(&existing_target, "replacement bytes"),
        Err(PmRustError::Io { .. })
    ));
    assert_eq!(fs::read_to_string(&existing_target)?, "foreign bytes");
    Ok(())
}

#[cfg(unix)]
#[test]
fn parent_directory_sync_reports_real_path_and_sync_failures()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let missing_parent = directory.path().join("missing");
    assert!(matches!(
        sync_parent(&missing_parent.join("target")),
        Err(PmRustError::Io { path, .. }) if path == missing_parent
    ));
    assert!(matches!(
        sync_parent(Path::new("/")),
        Err(PmRustError::InvalidCreateRequest { .. })
    ));
    // Opening the null device succeeds, but syncing it as a directory fails.
    // Unlike procfs, this also exercises the sync error on macOS.
    assert!(matches!(
        sync_parent(Path::new("/dev/null/target")),
        Err(PmRustError::Io { path, .. }) if path == Path::new("/dev/null")
    ));
    #[cfg(target_os = "linux")]
    assert!(matches!(
        sync_parent(Path::new("/proc/target")),
        Err(PmRustError::Io { path, .. }) if path == Path::new("/proc")
    ));
    Ok(())
}

#[test]
fn canonical_create_toon_round_trips_supported_strings() -> Result<(), Box<dyn std::error::Error>> {
    let mut runner = crate::test_depth::property_runner(
        64,
        file!(),
        concat!(
            module_path!(),
            "::",
            "canonical_create_toon_round_trips_supported_strings"
        ),
    );
    let executed = std::cell::Cell::new(0u32);
    runner.run(
        &(
            "[ -~]{0,40}",
            "[ -~]{0,80}",
            prop::collection::vec("[A-Za-z0-9._/-]{1,12}", 0..5),
        ),
        |(description, body, tags)| {
            executed.set(executed.get() + 1);
            let mut extra = Map::new();
            extra.insert(
                "author".to_owned(),
                Value::String("property-agent".to_owned()),
            );
            let document = ItemDocument {
                metadata: ItemMetadata {
                    id: "sample-property".to_owned(),
                    title: "Property create".to_owned(),
                    description,
                    item_type: "Task".to_owned(),
                    status: "open".to_owned(),
                    priority: 2,
                    tags,
                    created_at: TS.to_owned(),
                    updated_at: TS.to_owned(),
                    parent: None,
                    extra,
                },
                body,
            };
            let decoded = decode_item(
                Path::new("property.toon"),
                &canonical_item_bytes(&document)?,
            )?;
            prop_assert_eq!(decoded, document);
            Ok(())
        },
    )?;
    eprintln!("{} property cases executed", executed.get());
    Ok(())
}

#[test]
fn an_interrupted_history_write_is_recovered_before_the_retry_conflicts()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&settings("sample-", "toon", 1_800))?;
    fs::write(pm_root.join("history"), "blocks the history directory")?;
    assert!(matches!(
        create_item(&pm_root, request()),
        Err(PmRustError::Io { .. })
    ));
    assert!(pm_root.join("tasks/sample-unit.toon").is_file());
    assert!(
        pm_root
            .join("runtime/transactions/create-sample-unit.json")
            .is_file()
    );
    fs::remove_file(pm_root.join("history"))?;
    fs::create_dir(pm_root.join("history"))?;
    assert!(matches!(
        create_item(&pm_root, request()),
        Err(PmRustError::ItemAlreadyExists { .. })
    ));
    assert!(pm_root.join("history/sample-unit.jsonl").is_file());
    assert!(
        !pm_root
            .join("runtime/transactions/create-sample-unit.json")
            .exists()
    );
    Ok(())
}

#[test]
fn create_surfaces_lock_recovery_journal_and_item_stage_failures()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, lock_root) = root(&settings("sample-", "toon", 1_800))?;
    let held = acquire_lock(&lock_root, "sample-unit", "holder", &locks(1_800), false, 0)?;
    assert!(matches!(
        create_item(&lock_root, request()),
        Err(PmRustError::LockConflict { .. })
    ));
    drop(held);

    let (_directory, recovery_root) = root(&settings("sample-", "toon", 1_800))?;
    let invalid_journal = recovery_root.join("runtime/transactions/create-sample-unit.json");
    fs::create_dir_all(invalid_journal.parent().ok_or("journal parent")?)?;
    fs::write(&invalid_journal, "invalid")?;
    assert!(matches!(
        create_item(&recovery_root, request()),
        Err(PmRustError::RecoveryConflict { .. })
    ));

    let (_directory, journal_root) = root(&settings("sample-", "toon", 1_800))?;
    fs::write(journal_root.join("runtime"), "blocks transaction directory")?;
    assert!(matches!(
        create_item(&journal_root, request()),
        Err(PmRustError::Io { .. })
    ));

    let (_directory, item_root) = root(&settings("sample-", "toon", 1_800))?;
    fs::write(item_root.join("tasks"), "blocks item directory")?;
    assert!(matches!(
        create_item(&item_root, request()),
        Err(PmRustError::Io { .. })
    ));
    assert!(
        item_root
            .join("runtime/transactions/create-sample-unit.json")
            .is_file()
    );

    let (_directory, history_only_root) = root(&settings("sample-", "toon", 1_800))?;
    fs::create_dir(history_only_root.join("history"))?;
    fs::write(
        history_only_root.join("history/sample-unit.jsonl"),
        "existing history",
    )?;
    assert!(matches!(
        create_item(&history_only_root, request()),
        Err(PmRustError::ItemAlreadyExists { .. })
    ));
    Ok(())
}

#[cfg(any(unix, windows))]
#[test]
fn non_utf8_atomic_target_names_are_rejected() -> Result<(), Box<dyn std::error::Error>> {
    use std::ffi::OsString;
    #[cfg(unix)]
    use std::os::unix::ffi::OsStringExt;
    #[cfg(windows)]
    use std::os::windows::ffi::OsStringExt;

    let directory = tempfile::tempdir()?;
    #[cfg(unix)]
    let name = OsString::from_vec(vec![0xff]);
    #[cfg(windows)]
    let name = OsString::from_wide(&[0xD800]);
    let target = directory.path().join(name);
    #[cfg(windows)]
    {
        fs::write(&target, "original")?;
        assert!(target.is_file());
    }
    assert!(matches!(
        atomic_write(&target, "value"),
        Err(PmRustError::InvalidCreateRequest { .. })
    ));
    Ok(())
}

fn mutation_settings(wait_ms: u64) -> String {
    format!(
        r#"{{"id_prefix":"sample-","item_format":"toon","locks":{{"ttl_seconds":1800,"wait_ms":{wait_ms}}}}}"#
    )
}

#[test]
/// Covers the shared staging failure path with an unwritable handle.
fn stage_temporary_reports_write_and_sync_failures() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let read_only_path = directory.path().join("read-only.tmp");
    fs::write(&read_only_path, "original")?;
    let read_only = File::open(&read_only_path)?;
    assert!(matches!(
        stage_temporary(read_only, &directory.path().join("unused.tmp"), "value"),
        Err(PmRustError::Io { .. })
    ));
    Ok(())
}

#[test]
/// Covers every typed filesystem failure of the replacement publisher.
fn atomic_replace_surfaces_stage_and_publish_failures() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let blocker = directory.path().join("blocker");
    fs::write(&blocker, "file")?;
    // A parent that cannot become a directory fails during staging setup.
    assert!(matches!(
        atomic_replace(&blocker.join("target"), "value"),
        Err(PmRustError::Io { .. })
    ));
    // A directory target cannot be replaced by a rename.
    let target_directory = directory.path().join("target-directory");
    fs::create_dir(&target_directory)?;
    let staged = directory.path().join("staged.tmp");
    fs::write(&staged, "staged")?;
    assert!(matches!(
        publish_replacement(&staged, &target_directory),
        Err(PmRustError::Io { .. })
    ));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let locked = directory.path().join("locked");
        fs::create_dir(&locked)?;
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555))?;
        assert!(matches!(
            atomic_replace(&locked.join("sample-x.toon"), "value"),
            Err(PmRustError::Io { .. })
        ));
    }
    Ok(())
}

/// Failed publication preserves existing bytes, and success replaces without a prior unlink.
#[test]
fn replacement_failure_preserves_existing_target() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let target = directory.path().join("item.toon");
    let staged = directory.path().join("staged.tmp");
    fs::write(&target, "original")?;
    assert!(matches!(
        publish_replacement(&staged, &target),
        Err(PmRustError::Io { path, .. }) if path == target
    ));
    assert_eq!(fs::read_to_string(&target)?, "original");
    fs::write(&staged, "replacement")?;
    publish_replacement(&staged, &target)?;
    assert_eq!(fs::read_to_string(&target)?, "replacement");
    assert!(!staged.exists());
    Ok(())
}

#[test]
/// Covers history-append open and write failures as typed errors.
fn append_history_line_surfaces_open_and_write_failures() -> Result<(), Box<dyn std::error::Error>>
{
    let directory = tempfile::tempdir()?;
    let occupied = directory.path().join("occupied.jsonl");
    fs::create_dir(&occupied)?;
    assert!(matches!(
        append_history_line(&occupied, "", b"{\"op\":\"update\"}\n"),
        Err(PmRustError::Io { .. })
    ));
    // Null devices accept writes but cannot flush durable history. Exercise
    // that error on each OS instead of relying only on Linux's full device.
    #[cfg(unix)]
    assert!(matches!(
        append_history_line(Path::new("/dev/null"), "", b"line\n"),
        Err(PmRustError::Io { .. })
    ));
    #[cfg(windows)]
    assert!(matches!(
        append_history_line(Path::new("NUL"), "", b"line\n"),
        Err(PmRustError::Io { .. })
    ));
    #[cfg(target_os = "linux")]
    {
        // The Linux null-device convention fails every write after opening.
        assert!(matches!(
            append_history_line(Path::new("/dev/full"), "", b"line\n"),
            Err(PmRustError::Io { .. })
        ));
    }
    Ok(())
}

#[test]
/// Proves update, comment, and close fail fast on a live item lock.
fn in_place_mutations_refuse_a_live_lock_within_the_budget()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let _held = acquire_lock(&pm_root, "sample-unit", "holder", &locks(1_800), false, 0)?;
    let mut update = UpdateItem {
        id: "sample-unit".to_owned(),
        title: Some("Next".to_owned()),
        description: None,
        status: None,
        priority: None,
        tags: None,
        body: None,
        author: "unit-agent".to_owned(),
        timestamp: Some(TS.to_owned()),
        message: None,
        provenance_role: None,
        force_stale_lock: false,
    };
    assert!(matches!(
        update_item(&pm_root, update.clone()),
        Err(PmRustError::LockConflict { .. })
    ));
    assert!(matches!(
        comment_item(
            &pm_root,
            &CommentItem {
                id: "sample-unit".to_owned(),
                text: "text".to_owned(),
                author: "unit-agent".to_owned(),
                timestamp: Some(TS.to_owned()),
                message: None,
                provenance_role: None,
                force_stale_lock: false,
            }
        ),
        Err(PmRustError::LockConflict { .. })
    ));
    assert!(matches!(
        close_item(
            &pm_root,
            &pm_root,
            CloseItem {
                id: "sample-unit".to_owned(),
                reason: "reason".to_owned(),
                author: "unit-agent".to_owned(),
                timestamp: Some(TS.to_owned()),
                provenance_role: None,
                fields: CloseFields::default(),
                force_stale_lock: false,
            }
        ),
        Err(PmRustError::LockConflict { .. })
    ));
    update.title = Some("  ".to_owned());
    let (_other, unlocked_root) = root(&mutation_settings(0))?;
    create_item(
        &unlocked_root,
        CreateItem {
            id: "sample-unit".to_owned(),
            title: "Unit create".to_owned(),
            description: String::new(),
            item_type: "Task".to_owned(),
            status: "open".to_owned(),
            priority: 2,
            tags: Vec::new(),
            body: String::new(),
            author: "unit-agent".to_owned(),
            timestamp: Some(TS.to_owned()),
            message: None,
            provenance_role: None,
            force_stale_lock: false,
        },
    )?;
    // The live lock above still holds `pm_root`, so the blank-title refusal
    // is asserted against the unlocked tracker, which holds the item and no lock.
    assert!(matches!(
        update_item(&unlocked_root, update),
        Err(PmRustError::InvalidMutationRequest { .. })
    ));
    Ok(())
}

#[test]
/// Covers blank-author validation shared by every in-place mutation.
fn mutations_reject_blank_authors_before_any_locking() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let result = validate_mutation_request("   ", None);
    assert!(matches!(
        result,
        Err(PmRustError::InvalidMutationRequest { .. })
    ));
    Ok(())
}

#[test]
/// Covers the whole-field update surface including tag canonicalization.
fn update_applies_every_supported_field_and_canonicalizes_tags()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let result = update_item(
        &pm_root,
        UpdateItem {
            id: "sample-unit".to_owned(),
            title: Some("Updated title".to_owned()),
            description: Some("Updated description".to_owned()),
            status: Some("in_progress".to_owned()),
            priority: Some(4),
            tags: Some(vec![
                "zulu".to_owned(),
                "alpha".to_owned(),
                "zulu".to_owned(),
            ]),
            body: Some("Updated body".to_owned()),
            author: "unit-agent".to_owned(),
            timestamp: Some(TS.to_owned()),
            message: Some("whole-field update".to_owned()),
            provenance_role: None,
            force_stale_lock: false,
        },
    )?;
    assert_eq!(result.item.metadata.tags, vec!["alpha", "zulu"]);
    assert_eq!(result.item.body, "Updated body");
    let stored = decode_item(
        &pm_root.join("tasks/sample-unit.toon"),
        &fs::read_to_string(pm_root.join("tasks/sample-unit.toon"))?,
    )?;
    assert_eq!(stored.metadata.description, "Updated description");
    assert_eq!(stored.metadata.priority, 4);
    Ok(())
}

#[test]
/// Covers the remaining per-field refusals of the update surface.
fn update_refuses_blank_titles_statuses_and_out_of_range_priorities()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    for request in [
        UpdateItem {
            id: "sample-unit".to_owned(),
            title: Some("  ".to_owned()),
            description: None,
            status: None,
            priority: None,
            tags: None,
            body: None,
            author: "unit-agent".to_owned(),
            timestamp: Some(TS.to_owned()),
            message: None,
            provenance_role: None,
            force_stale_lock: false,
        },
        UpdateItem {
            id: "sample-unit".to_owned(),
            title: Some("Keep".to_owned()),
            description: None,
            status: None,
            priority: Some(5),
            tags: None,
            body: None,
            author: "unit-agent".to_owned(),
            timestamp: Some(TS.to_owned()),
            message: None,
            provenance_role: None,
            force_stale_lock: false,
        },
    ] {
        assert!(matches!(
            update_item(&pm_root, request),
            Err(PmRustError::InvalidMutationRequest { .. })
        ));
    }
    Ok(())
}

#[test]
/// Reports items stored under more than one type folder as duplicates.
fn locate_item_reports_duplicates_across_type_folders() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    fs::create_dir(pm_root.join("issues"))?;
    fs::copy(
        pm_root.join("tasks/sample-unit.toon"),
        pm_root.join("issues/sample-unit.toon"),
    )?;
    assert!(matches!(
        locate_item(&pm_root, "sample-unit"),
        Err(PmRustError::DuplicateItemId { .. })
    ));
    Ok(())
}

/// Writes one durable in-place mutation journal for the sample item.
///
/// The `before_item_hash` is read from the item currently on disk so the
/// journal mirrors what `commit_mutation` records: the hash of the
/// pre-mutation document. Scenarios that leave the pre-mutation item in place
/// before writing the journal therefore produce a journal recovery can roll
/// forward; scenarios that remove or corrupt the item first produce a hash
/// that matches neither image, so recovery refuses.
fn write_mutation_journal(
    pm_root: &Path,
    operation: &str,
    item_bytes: &str,
    history_bytes: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let item_path = pm_root.join("tasks/sample-unit.toon");
    let before_item_hash = fs::read_to_string(&item_path)
        .ok()
        .and_then(|bytes| {
            crate::item::decode_item(&item_path, &bytes)
                .ok()
                .map(|document| history::document_hash(&OrderedDocument::from_document(&document)))
        })
        .unwrap_or_else(|| EMPTY_DOCUMENT_HASH.to_owned());
    let journal = MutationJournal {
        version: 1,
        id: "sample-unit".to_owned(),
        item_type: "Task".to_owned(),
        item_bytes: item_bytes.to_owned(),
        history_bytes: history_bytes.to_owned(),
        before_item_hash,
    };
    let journal_path = pm_root
        .join("runtime/transactions")
        .join(format!("{operation}-sample-unit.json"));
    let _ = fs::remove_file(&journal_path);
    let serialized = serde_json::to_string(&journal).map_err(|error| format!("{error}"))?;
    fs::write(&journal_path, format!("{serialized}\n"))?;
    Ok(())
}

/// Updates the fixture title using the real native request path.
fn cross_operation_update(
    pm_root: &Path,
    title: &str,
) -> Result<MutationResult, Box<dyn std::error::Error>> {
    Ok(update_item(
        pm_root,
        serde_json::from_value(serde_json::json!({
            "id": "sample-unit", "title": title, "author": "unit-agent", "timestamp": TS
        }))?,
    )?)
}

/// Appends a fixture comment using the real native request path.
fn cross_operation_comment(
    pm_root: &Path,
    text: &str,
) -> Result<MutationResult, Box<dyn std::error::Error>> {
    Ok(comment_item(
        pm_root,
        &serde_json::from_value(serde_json::json!({
            "id": "sample-unit", "text": text, "author": "unit-agent", "timestamp": TS
        }))?,
    )?)
}

/// Constructs the exact first-rename crash state without stopping a process.
/// The native mutator supplies canonical after bytes and its single history
/// line; restoring both before images and writing the journal leaves precisely
/// the durable state before `commit_mutation`'s first item rename.
fn pending_cross_operation_journal(
    pm_root: &Path,
    operation: &str,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let item_path = pm_root.join("tasks/sample-unit.toon");
    let history_path = pm_root.join("history/sample-unit.jsonl");
    let before_item = fs::read_to_string(&item_path)?;
    let before_history = fs::read_to_string(&history_path)?;
    match operation {
        "update" => cross_operation_update(pm_root, "Recovered title")?,
        "comment" => cross_operation_comment(pm_root, "Recovered comment")?,
        _ => return Err("unsupported fixture operation".into()),
    };
    let item_bytes = fs::read_to_string(&item_path)?;
    let after_history = fs::read_to_string(&history_path)?;
    let history_bytes = after_history
        .strip_prefix(&before_history)
        .ok_or("history prefix")?;
    fs::write(&item_path, before_item)?;
    fs::write(&history_path, before_history)?;
    write_mutation_journal(pm_root, operation, &item_bytes, history_bytes)?;
    Ok(pm_root.join(format!("runtime/transactions/{operation}-sample-unit.json")))
}

/// Replayed transactions and later writes must form one complete hash chain.
fn assert_cross_operation_history(pm_root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let raw = fs::read_to_string(pm_root.join("history/sample-unit.jsonl"))?;
    let entries = raw
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(entries.len(), 4);
    for pair in entries.windows(2) {
        assert!(pair[0]["after_hash"].is_string());
        assert_eq!(pair[0]["after_hash"], pair[1]["before_hash"]);
    }
    let (_, document) = locate_item(pm_root, "sample-unit")?;
    assert_eq!(
        entries[3]["after_hash"],
        history::document_hash(&OrderedDocument::from_document(&document))
    );
    Ok(())
}

#[test]
/// An interrupted update must recover before a comment, allowing another update.
fn cross_operation_journal_update_comment_update() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let journal = pending_cross_operation_journal(&pm_root, "update")?;
    cross_operation_comment(&pm_root, "Later comment")?;
    let result = cross_operation_update(&pm_root, "Final title")?;
    assert_eq!(
        result.item.metadata.extra["comments"][0]["text"],
        "Later comment"
    );
    assert!(!journal.exists());
    assert_cross_operation_history(&pm_root)
}

#[test]
/// An interrupted comment must recover before an update, allowing another comment.
fn cross_operation_journal_comment_update_comment() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let journal = pending_cross_operation_journal(&pm_root, "comment")?;
    cross_operation_update(&pm_root, "Later title")?;
    let result = cross_operation_comment(&pm_root, "Final comment")?;
    assert_eq!(result.item.metadata.title, "Later title");
    let comments = result.item.metadata.extra["comments"]
        .as_array()
        .ok_or("comments")?;
    assert_eq!(comments.len(), 2);
    assert!(
        comments
            .iter()
            .any(|row| row["text"] == "Recovered comment")
    );
    assert!(!journal.exists());
    assert_cross_operation_history(&pm_root)
}

#[test]
/// Recovery drains this item's journal while preserving other items byte for byte.
fn cross_operation_journal_leaves_other_items_untouched() -> Result<(), Box<dyn std::error::Error>>
{
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let mut other = request();
    // The other ID deliberately ends with the target ID: suffix matching alone
    // would select its journal too.
    other.id = "sample-other-sample-unit".to_owned();
    create_item(&pm_root, other)?;
    let other_item = pm_root.join("tasks/sample-other-sample-unit.toon");
    let other_history = pm_root.join("history/sample-other-sample-unit.jsonl");
    let item_bytes = fs::read(&other_item)?;
    let history_bytes = fs::read(&other_history)?;
    let other_document = decode_item(&other_item, &fs::read_to_string(&other_item)?)?;
    update_item(
        &pm_root,
        serde_json::from_value(serde_json::json!({
            "id": "sample-other-sample-unit", "title": "Other pending title",
            "author": "unit-agent", "timestamp": TS
        }))?,
    )?;
    let after_history = fs::read_to_string(&other_history)?;
    let other_journal = MutationJournal {
        version: 1,
        id: other_document.metadata.id.clone(),
        item_type: "Task".to_owned(),
        item_bytes: fs::read_to_string(&other_item)?,
        history_bytes: after_history
            .strip_prefix(std::str::from_utf8(&history_bytes)?)
            .ok_or("other history prefix")?
            .to_owned(),
        before_item_hash: history::document_hash(&OrderedDocument::from_document(&other_document)),
    };
    fs::write(&other_item, &item_bytes)?;
    fs::write(&other_history, &history_bytes)?;
    let other_path = pm_root.join("runtime/transactions/update-sample-other-sample-unit.json");
    let journal_bytes = serde_json::to_string_pretty(&other_journal)?;
    fs::write(&other_path, &journal_bytes)?;
    pending_cross_operation_journal(&pm_root, "update")?;
    cross_operation_comment(&pm_root, "Target comment")?;
    cross_operation_update(&pm_root, "Target title")?;
    assert_eq!(fs::read(&other_item)?, item_bytes);
    assert_eq!(fs::read(&other_history)?, history_bytes);
    assert_eq!(fs::read_to_string(other_path)?, journal_bytes);
    assert_cross_operation_history(&pm_root)
}

#[test]
/// Every operation name is recovered, with multiple journals replayed in filename order.
fn cross_operation_journal_drains_all_in_deterministic_order()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let item_path = pm_root.join("tasks/sample-unit.toon");
    let history_path = pm_root.join("history/sample-unit.jsonl");
    let before_item = fs::read(&item_path)?;
    let before_history = fs::read(&history_path)?;
    let first = pending_cross_operation_journal(&pm_root, "update")?;
    let first_bytes = fs::read(&first)?;
    recover_mutation(&pm_root, "update", "sample-unit")?;
    let second = pending_cross_operation_journal(&pm_root, "comment")?;
    let transactions = pm_root.join("runtime/transactions");
    // Deliberately create zeta first: directory enumeration must not determine order.
    let zeta = transactions.join("zeta-sample-unit.json");
    fs::rename(second, &zeta)?;
    let alpha = transactions.join("alpha-sample-unit.json");
    fs::write(&alpha, first_bytes)?;
    fs::write(&item_path, before_item)?;
    fs::write(&history_path, before_history)?;
    // Unrelated files, malformed foreign journals and similarly named suffixes
    // must never be read or removed by this item's recovery.
    for name in [
        "README",
        "update-sample-other.json",
        "update-sample-unit.json.tmp",
    ] {
        fs::write(transactions.join(name), "unrelated")?;
    }
    let result = cross_operation_update(&pm_root, "Final title")?;
    assert_eq!(
        result.item.metadata.extra["comments"][0]["text"],
        "Recovered comment"
    );
    assert!(!alpha.exists());
    assert!(!zeta.exists());
    assert_eq!(fs::read_dir(transactions)?.count(), 3);
    assert_cross_operation_history(&pm_root)
}

#[test]
/// A create attempt must drain other operation journals before refusing an existing ID.
fn cross_operation_journal_create_drains_pending_comment() -> Result<(), Box<dyn std::error::Error>>
{
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let journal = pending_cross_operation_journal(&pm_root, "comment")?;
    assert!(matches!(
        create_item(&pm_root, request()),
        Err(PmRustError::ItemAlreadyExists { .. })
    ));
    assert!(!journal.exists());
    let (_, item) = locate_item(&pm_root, "sample-unit")?;
    assert_eq!(
        item.metadata.extra["comments"][0]["text"],
        "Recovered comment"
    );
    assert_eq!(
        fs::read_to_string(pm_root.join("history/sample-unit.jsonl"))?
            .lines()
            .count(),
        2
    );
    Ok(())
}

#[test]
/// A comment finishes a partially published create using the original create rules.
fn cross_operation_journal_comment_finishes_create_history()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root, _item, _history, journal) = completed_transaction()?;
    write_journal(&pm_root, &journal)?;
    let history_path = pm_root.join("history/sample-unit.jsonl");
    fs::remove_file(&history_path)?;
    cross_operation_comment(&pm_root, "After recovered create")?;
    assert!(
        !pm_root
            .join("runtime/transactions/create-sample-unit.json")
            .exists()
    );
    let raw = fs::read_to_string(history_path)?;
    let entries = raw
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["op"], "create");
    assert_eq!(entries[0]["after_hash"], entries[1]["before_hash"]);
    Ok(())
}

#[test]
/// Foreign bytes refuse before the new operation and retain an actionable journal.
fn cross_operation_journal_conflict_names_journal_and_remedy()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let journal = pending_cross_operation_journal(&pm_root, "update")?;
    let journal_bytes = fs::read(&journal)?;
    let history_path = pm_root.join("history/sample-unit.jsonl");
    let history_bytes = fs::read(&history_path)?;
    let item_path = pm_root.join("tasks/sample-unit.toon");
    fs::write(&item_path, "foreign bytes")?;
    let error = cross_operation_comment(&pm_root, "Must not commit")
        .err()
        .ok_or("expected conflict")?;
    let Some(PmRustError::RecoveryConflict { id, reason }) = error.downcast_ref::<PmRustError>()
    else {
        return Err(format!("expected typed recovery conflict, got {error}").into());
    };
    assert_eq!(id, "sample-unit");
    assert!(reason.contains("runtime/transactions/update-sample-unit.json"));
    assert!(reason.contains("neither"));
    assert!(reason.contains("reconcile"));
    assert!(reason.contains("retry"));
    assert_eq!(fs::read_to_string(item_path)?, "foreign bytes");
    assert_eq!(fs::read(history_path)?, history_bytes);
    assert_eq!(fs::read(journal)?, journal_bytes);
    Ok(())
}

#[test]
/// Discovery errors must refuse instead of skipping recovery and committing a mutation.
fn cross_operation_journal_discovery_errors_preserve_item() -> Result<(), Box<dyn std::error::Error>>
{
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let transactions = pm_root.join("runtime/transactions");
    fs::remove_dir(&transactions)?;
    fs::write(&transactions, "not a directory")?;
    let item_path = pm_root.join("tasks/sample-unit.toon");
    let before = fs::read(&item_path)?;
    let error = cross_operation_comment(&pm_root, "Must not commit")
        .err()
        .ok_or("expected I/O refusal")?;
    assert!(
        matches!(error.downcast_ref::<PmRustError>(), Some(PmRustError::Io { path, .. }) if path == &transactions)
    );
    assert_eq!(fs::read(item_path)?, before);
    Ok(())
}

#[test]
/// A contender cannot replay journals before acquiring the item's existing lock.
fn cross_operation_journal_recovery_waits_for_item_lock() -> Result<(), Box<dyn std::error::Error>>
{
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let journal = pending_cross_operation_journal(&pm_root, "update")?;
    let item_path = pm_root.join("tasks/sample-unit.toon");
    let before = fs::read(&item_path)?;
    let journal_bytes = fs::read(&journal)?;
    let lock = acquire_lock(&pm_root, "sample-unit", "incumbent", &locks(1800), false, 0)?;
    let error = cross_operation_comment(&pm_root, "Contending comment")
        .err()
        .ok_or("expected lock refusal")?;
    assert!(matches!(
        error.downcast_ref::<PmRustError>(),
        Some(PmRustError::LockConflict { .. })
    ));
    assert_eq!(fs::read(&item_path)?, before);
    assert_eq!(fs::read(&journal)?, journal_bytes);
    drop(lock);
    let result = cross_operation_comment(&pm_root, "After lock release")?;
    assert_eq!(result.item.metadata.title, "Recovered title");
    assert!(!journal.exists());
    Ok(())
}

/// The newest judged run of each linked command decides. The expected texts are those the
/// published close of 2026.12.31 computes for the same records.
#[test]
#[allow(
    clippy::too_many_lines,
    reason = "One table keeps every recorded shape beside its published result"
)]
fn recorded_runs_decide_about_linked_tests() -> Result<(), Box<dyn std::error::Error>> {
    let rows = |commands: &[&str]| {
        commands
            .iter()
            .map(|command| serde_json::json!({"command":command}))
            .collect::<Vec<_>>()
    };
    let run = |id: &str,
               status: &str,
               [passed, failed, skipped]: [u64; 3],
               commands: Option<&[&str]>| {
        let mut run = serde_json::json!({"run_id":id,"status":status,"passed":passed,"failed":failed,"skipped":skipped});
        if let Some(commands) = commands {
            run["executions"] = rows(commands).into();
        }
        run
    };
    let with = |mut run: Value, key: &str, value: Value| {
        run[key] = value;
        run
    };
    let many = (0..32).map(|index| format!("c{index}")).collect::<Vec<_>>();
    let many = many.iter().map(String::as_str).collect::<Vec<_>>();
    let mut named = many.clone();
    named[0] = "one";
    let failed = run("r1", "failed", [0, 1, 0], Some(&["one"]));
    let after = |later: Value| vec![failed.clone(), later];
    let one = rows(&[" one "]);
    let two = rows(&["one", "two"]);
    let twice = rows(&["one", "one"]);
    let mut with_path = one.clone();
    with_path.extend([
        serde_json::json!({"path":"x"}),
        serde_json::json!({"command":" "}),
    ]);
    let counted = serde_json::json!(40);
    for (tests, runs, expected) in [
        (&one, vec![failed.clone()], "1 of 1 tests in r1"),
        (&one, vec![], ""),
        (
            &one,
            after(run("r2", "passed", [1, 0, 0], Some(&["one"]))),
            "",
        ),
        (
            &one,
            after(run("r2", "stopped", [1, 0, 0], Some(&["one"]))),
            "1 of 1 tests in r1",
        ),
        (
            &one,
            vec![with(
                run("r1", "failed", [1, 0, 2], Some(&["one"])),
                "fail_on_skipped_triggered",
                serde_json::json!(true),
            )],
            "2 of 3 tests in r1",
        ),
        (
            &two,
            after(run("r2", "failed", [1, 1, 0], Some(&["two", "other"]))),
            "1 of 2 tests in r2, 1 of 1 tests in r1",
        ),
        (&rows(&["two"]), vec![failed.clone()], ""),
        // A passed run has to list a command as often as it is linked, and to skip none.
        (
            &twice,
            after(run("r2", "passed", [1, 0, 0], Some(&["one"]))),
            "1 of 1 tests in r1",
        ),
        (
            &twice,
            after(run("r2", "passed", [2, 0, 0], Some(&["one", "one"]))),
            "",
        ),
        (
            &one,
            after(run("r2", "passed", [1, 0, 1], Some(&["one", "two"]))),
            "1 of 1 tests in r1",
        ),
        // An early release stored the counts alone.
        (&two, after(run("r2", "passed", [2, 0, 0], None)), ""),
        (&with_path, after(run("r2", "passed", [1, 0, 2], None)), ""),
        (
            &one,
            after(run("r2", "passed", [1, 0, 1], None)),
            "1 of 1 tests in r1",
        ),
        (
            &one,
            after(run("r2", "passed", [0, 0, 1], None)),
            "1 of 1 tests in r1",
        ),
        (
            &one,
            vec![run("r1", "failed", [1, 1, 0], None)],
            "1 of 2 tests in r1",
        ),
        // A full list can leave out a command that ran.
        (
            &one,
            after(with(
                run("r2", "passed", [40, 0, 0], Some(&many)),
                "linked_tests",
                counted.clone(),
            )),
            "",
        ),
        (
            &one,
            after(run("r2", "passed", [40, 0, 0], Some(&many))),
            "1 of 1 tests in r1",
        ),
        (
            &one,
            after(run("r2", "passed", [40, 0, 0], Some(&named))),
            "",
        ),
        (
            &one,
            after(with(
                run("r2", "passed", [39, 0, 1], Some(&named)),
                "linked_tests",
                counted,
            )),
            "1 of 1 tests in r1",
        ),
        (
            &one,
            after(with(
                run("r2", "passed", [32, 0, 0], Some(&many)),
                "linked_tests",
                serde_json::json!(32),
            )),
            "1 of 1 tests in r1",
        ),
        (
            &one,
            vec![run("r1", "failed", [39, 1, 0], Some(&many))],
            "1 of 40 tests in r1",
        ),
    ] {
        let (_directory, pm_root) = root("{}")?;
        let mut document = create_item(&pm_root, request())?.item;
        let extra = &mut document.metadata.extra;
        extra.insert("tests".to_owned(), tests.clone().into());
        extra.insert("test_runs".to_owned(), runs.clone().into());
        let recording = serde_json::json!({"testing":{"record_results_to_items":true}});
        assert_eq!(
            close_failed_tests(&document, &recording, "strict"),
            expected,
            "{runs:?}"
        );
        assert_eq!(close_failed_tests(&document, &recording, "off"), "");
        assert_eq!(
            close_failed_tests(&document, &serde_json::json!({}), "strict"),
            ""
        );
        document
            .metadata
            .extra
            .insert("duplicate_of".to_owned(), serde_json::json!("sample-two"));
        assert_eq!(close_failed_tests(&document, &recording, "strict"), "");
    }
    Ok(())
}

/// Applies an update given as JSON, with the evidence options of the command line.
fn update_with(
    pm_root: &Path,
    fields: &Value,
    evidence: [Option<&str>; 3],
) -> Result<MutationResult, Box<dyn std::error::Error>> {
    let mut request = serde_json::json!({"id":"sample-unit","author":"unit-agent","timestamp":TS});
    for (key, value) in fields.as_object().into_iter().flatten() {
        request[key] = value.clone();
    }
    let [resolution, expected_result, actual_result] =
        evidence.map(|value| value.map(str::to_owned));
    let options = UpdateOptions {
        resolution,
        expected_result,
        actual_result,
        ..UpdateOptions::default()
    };
    let request = serde_json::from_value(request)?;
    Ok(update_item_with_options(
        pm_root, pm_root, request, &options,
    )?)
}

/// The code of a refused update.
fn refused_code(result: Result<MutationResult, Box<dyn std::error::Error>>) -> Option<String> {
    let error = result.err()?.downcast::<PmRustError>().ok()?;
    match *error {
        PmRustError::CommandRefusal { context, .. } => {
            Some(context["code"].as_str().unwrap_or_default().to_owned())
        }
        _ => None,
    }
}

/// An update to the close status closes the item with its other fields in one record, and
/// names the status again without a second closure.
#[test]
fn update_closes_an_item_once() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let closing = serde_json::json!({"status":"Closed","message":"Done","title":"New","priority":0,
        "tags":["a"],"body":"Text","description":"More"});
    let closed = update_with(&pm_root, &closing, [Some("R"), Some(""), None])?;
    // The status, three closure fields, the resolution, a blank one and five fields of the item.
    assert_eq!(closed.update_changed_field_count, 11);
    assert_eq!(closed.warnings, ["auto_routed_from_update_to_close"]);
    assert_eq!(closed.close_receipt, None);
    assert_eq!(closed.item.metadata.status, "closed");
    assert_eq!(closed.item.metadata.extra["resolution"], "R");
    assert!(!closed.item.metadata.extra.contains_key("expected_result"));
    let history_path = pm_root.join("history/sample-unit.jsonl");
    let history = fs::read_to_string(&history_path)?;
    assert_eq!(history.lines().count(), 2);
    let again = serde_json::json!({"status":"closed","message":"Again"});
    let unchanged = update_with(&pm_root, &again, [None; 3])?;
    assert_eq!(unchanged.warnings, [TERMINAL_STATE_UNCHANGED]);
    assert_eq!(unchanged.update_changed_field_count, 0);
    assert_eq!(unchanged.after_hash, closed.after_hash);
    assert_eq!(fs::read_to_string(&history_path)?, history);
    let edited = serde_json::json!({"status":"closed","title":"Newer"});
    let edited = update_with(&pm_root, &edited, [None; 3])?;
    assert_eq!(edited.warnings, [TERMINAL_STATE_UNCHANGED]);
    assert_eq!(edited.item.metadata.extra["close_reason"], "Done");
    Ok(())
}

/// The policies of a closure refuse a closing update, and nothing is stored.
#[test]
fn update_obeys_the_close_policies() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(
        r#"{"id_prefix":"sample-","item_format":"toon","locks":{"ttl_seconds":1800,"wait_ms":0},
        "governance":{"preset":"custom","require_close_reason":true,"close_validation_default":"strict"}}"#,
    )?;
    create_item(&pm_root, request())?;
    let item_path = pm_root.join("tasks/sample-unit.toon");
    let stored = fs::read_to_string(&item_path)?;
    let evidence = [Some("R"), Some("E"), Some("A")];
    for (fields, evidence, code) in [
        (
            serde_json::json!({"status":"nonsense"}),
            [None; 3],
            "invalid_argument_value",
        ),
        (
            serde_json::json!({"status":"closed"}),
            evidence,
            "close_reason_required",
        ),
        (
            serde_json::json!({"status":"closed","message":"Done"}),
            [Some("R"), None, None],
            "close_validation_missing_fields",
        ),
    ] {
        assert_eq!(
            refused_code(update_with(&pm_root, &fields, evidence)).as_deref(),
            Some(code)
        );
        assert_eq!(fs::read_to_string(&item_path)?, stored);
    }
    let fields = serde_json::json!({"status":"closed","message":"Done"});
    assert_eq!(
        update_with(&pm_root, &fields, evidence)?.update_changed_field_count,
        7
    );
    Ok(())
}

/// A recorded test failure stops a strict closure, and its advice follows the command.
#[test]
fn closures_judge_recorded_test_failures() -> Result<(), Box<dyn std::error::Error>> {
    for policy in ["strict", "warn"] {
        let (_directory, pm_root) = root(
            &serde_json::json!({"id_prefix":"sample-","item_format":"toon",
                "locks":{"ttl_seconds":1800,"wait_ms":0},"testing":{"record_results_to_items":true},
                "governance":{"preset":"custom","close_validation_default":policy}})
            .to_string(),
        )?;
        let mut document = create_item(&pm_root, request())?.item;
        for (key, value) in [
            ("resolution", serde_json::json!("R")),
            ("expected_result", serde_json::json!("E")),
            ("actual_result", serde_json::json!("A")),
            (
                "tests",
                serde_json::json!([{"command":"exit 7","scope":"project"}]),
            ),
            (
                "test_runs",
                serde_json::json!([{"run_id":"r1","status":"failed","passed":0,"failed":1,"skipped":0}]),
            ),
        ] {
            document.metadata.extra.insert(key.to_owned(), value);
        }
        fs::write(
            pm_root.join("tasks/sample-unit.toon"),
            canonical_item_bytes(&document)?,
        )?;
        let hash = history::document_hash(&OrderedDocument::from_document(&document));
        let fields = serde_json::json!({"id":"sample-unit","author":"unit-agent","timestamp":TS,
            "status":"closed","message":"Done"});
        let options = UpdateOptions {
            expect_hash: Some(hash.clone()),
            ..UpdateOptions::default()
        };
        let guarded = update_item_with_options(
            &pm_root,
            &pm_root,
            serde_json::from_value(fields.clone())?,
            &options,
        );
        if policy == "warn" {
            let warnings = guarded?.warnings;
            assert!(
                warnings[0].starts_with("close_linked_test_failed:sample-unit:1 of 1 tests in r1:")
            );
            assert_eq!(warnings[1..], ["auto_routed_from_update_to_close"]);
            continue;
        }
        let plain = update_item(&pm_root, serde_json::from_value(fields)?);
        let closed = close_item(&pm_root, &pm_root, closure_request());
        for (result, guard) in [
            (guarded, Some(hash.as_str())),
            (plain, None),
            (closed, None),
        ] {
            let Err(PmRustError::CommandRefusal { context, .. }) = result else {
                return Err("expected a refusal over a failed test".into());
            };
            assert_eq!(context["code"], "close_linked_test_failed");
            assert_eq!(
                context["next_steps"].to_string().contains(&hash),
                guard.is_some()
            );
        }
    }
    Ok(())
}

/// Work that had ended returns with its earlier results, and canceling releases the claim of
/// another principal.
#[test]
fn update_moves_an_item_between_its_end_and_active_work() -> Result<(), Box<dyn std::error::Error>>
{
    let (_directory, pm_root) = root(
        r#"{"id_prefix":"sample-","item_format":"toon","locks":{"ttl_seconds":1800,"wait_ms":0},
        "governance":{"preset":"custom","ownership_enforcement":"warn"}}"#,
    )?;
    create_item(&pm_root, request())?;
    for (fields, evidence, changed) in [
        (serde_json::json!({}), Some("Plan"), 1),
        // A value that the item holds already changes nothing.
        (serde_json::json!({"description":"More"}), Some("Plan"), 1),
    ] {
        let updated = update_with(&pm_root, &fields, [None, evidence, None])?;
        assert_eq!(updated.update_changed_field_count, changed);
    }
    update_with(&pm_root, &serde_json::json!({}), [None, None, Some("Seen")])?;
    let mut closing = closure_request();
    closing.fields.expected_result = Some("Fixed".to_owned());
    close_item(&pm_root, &pm_root, closing)?;
    let open = serde_json::json!({"status":"open"});
    let opened = update_with(&pm_root, &open, [None; 3])?;
    assert_eq!(opened.warnings.len(), 2);
    assert!(opened.warnings[0].starts_with("terminal_evidence_cleared:sample-unit:closed_at"));
    assert!(opened.warnings[1].starts_with("earlier_results_restored:sample-unit:expected_result"));
    assert_eq!(opened.item.metadata.extra["expected_result"], "Plan");
    assert_eq!(opened.released_claim, None);
    let item_path = pm_root.join("tasks/sample-unit.toon");
    let item = fs::read_to_string(&item_path)?;
    fs::write(&item_path, format!("{item}assignee: other-agent\n"))?;
    let canceled = update_with(
        &pm_root,
        &serde_json::json!({"status":"cancelled"}),
        [None; 3],
    )?;
    assert_eq!(
        canceled.warnings,
        [
            "ownership_warning:assignee_conflict:sample-unit:other-agent",
            "claim_released:sample-unit:other-agent"
        ]
    );
    assert_eq!(
        canceled.released_claim.ok_or("released claim")?["previous_assignee"],
        "other-agent"
    );
    assert_eq!(canceled.item.metadata.status, "canceled");
    assert!(!canceled.item.metadata.extra.contains_key("assignee"));
    let again = serde_json::json!({"status":"canceled","priority":1});
    let again = update_with(&pm_root, &again, [None, Some("Left"), None])?;
    assert_eq!((again.released_claim, again.warnings.len()), (None, 0));
    // A history that cannot be read has no earlier state to return to.
    let history_path = pm_root.join("history/sample-unit.jsonl");
    let history = fs::read_to_string(&history_path)?;
    fs::write(&history_path, format!("broken\n{history}"))?;
    assert_eq!(
        refused_code(update_with(&pm_root, &open, [None; 3])).as_deref(),
        Some("history_json_invalid")
    );
    Ok(())
}

/// Close advice keeps its manual steps where no command can name the tracker.
#[test]
fn close_advice_omits_commands_it_cannot_carry() -> Result<(), Box<dyn std::error::Error>> {
    let request = closure_request();
    let children = ["sample-child".to_owned()];
    for (tracker, named) in [
        (PathBuf::from("tracker"), true),
        // Representable as an argument, but not in a command that can be pasted.
        (PathBuf::from("line\nbreak"), false),
        (
            PathBuf::from(crate::test_native_path::non_utf8_component()),
            false,
        ),
    ] {
        for failed in [false, true] {
            let PmRustError::CommandRefusal { context, .. } =
                active_children_refusal(&tracker, &request, &children, failed, false)
            else {
                return Err("expected a refusal over open children".into());
            };
            assert_eq!(context["recovery"]["next_best_command"].is_string(), named);
            let steps = context["next_steps"].as_array().ok_or("steps")?;
            assert!(steps.iter().any(|step| {
                step.as_str()
                    .is_some_and(|step| step.starts_with("Close each finished one"))
            }));
            // A closing update is repeated as a whole, and no single command replaces it.
            let PmRustError::CommandRefusal {
                context: update, ..
            } = active_children_refusal(&tracker, &request, &children, failed, true)
            else {
                return Err("expected a refusal over open children".into());
            };
            assert!(
                update["required"]
                    .as_str()
                    .is_some_and(|text| text.ends_with("then repeat the same update."))
            );
            assert!(
                !update["next_steps"]
                    .to_string()
                    .contains("close sample-unit")
            );
            assert_eq!(
                steps.iter().any(|step| step
                    .as_str()
                    .is_some_and(|step| step.contains("--validate-close warn")
                        && step.contains("sample-unit"))),
                named && !failed
            );
        }
        let Err(PmRustError::CommandRefusal { context, .. }) = close_test_warning(
            &tracker,
            &request,
            "strict",
            "1 of 1 tests in r1",
            false,
            None,
        ) else {
            return Err("expected a refusal over a failed test".into());
        };
        assert_eq!(context["code"], "close_linked_test_failed");
        assert_eq!(context["recovery"]["next_best_command"].is_string(), named);
        assert_eq!(
            context["next_steps"].as_array().map(Vec::len),
            Some(if named { 2 } else { 1 })
        );
        let warning = close_test_warning(
            &tracker,
            &request,
            "warn",
            "1 of 1 tests in r1",
            false,
            None,
        )?;
        assert!(warning.starts_with("close_linked_test_failed:sample-unit:1 of 1 tests in r1:"));
        assert_eq!(warning.contains("--author=unit-agent"), named);
        assert_eq!(warning.contains("test sample-unit --run"), named);
    }
    // An author the caller did not name stays out, and the override of the caller stays in.
    let mut resolved = closure_request();
    resolved.fields.author_resolved = true;
    resolved.fields.force = true;
    let warning = close_test_warning(Path::new("tracker"), &resolved, "warn", "x", false, None)?;
    assert!(
        warning.ends_with(" test sample-unit --run --force"),
        "{warning}"
    );
    Ok(())
}

/// A closing update that expected a revision needs the one after the recorded test run.
#[test]
fn closing_update_repeats_with_the_revision_after_the_run() -> Result<(), Box<dyn std::error::Error>>
{
    for (revision, repeat, guard) in [
        (None, "then repeat the same update.", false),
        (
            Some("abc"),
            "then repeat the same update with the item_hash that pm get reports after the run.",
            true,
        ),
    ] {
        let mut closing = closure_request();
        closing.fields.message = Some("Left out".to_owned());
        let Err(PmRustError::CommandRefusal { context, .. }) = close_test_warning(
            Path::new("tracker"),
            &closing,
            "strict",
            "1 of 1 tests in r1",
            true,
            revision,
        ) else {
            return Err("expected a refusal over a failed test".into());
        };
        assert!(
            context["required"]
                .as_str()
                .is_some_and(|text| text.ends_with(repeat))
        );
        let steps = context["next_steps"].to_string();
        assert!(steps.contains("only pm close takes the reason why"));
        assert!(!steps.contains("Left out"));
        assert_eq!(steps.contains("--expect-hash=sample-unit=abc"), guard);
    }
    Ok(())
}

/// A pending transaction waits beside a history that ends in a cut-off line, and is
/// completed once the line is gone.
#[test]
fn recovery_waits_for_the_repair_of_a_torn_history() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let item_path = pm_root.join("tasks/sample-unit.toon");
    let history_path = pm_root.join("history/sample-unit.jsonl");
    let journal_path = pm_root.join("runtime/transactions/update-sample-unit.json");
    let original_item = fs::read_to_string(&item_path)?;
    let original_history = fs::read_to_string(&history_path)?;
    let updated_item = original_item.replace("Unit create", "Recovered title");
    let line = "{\"ts\":\"stub\",\"op\":\"update\"}\n";
    let torn = format!("{original_history}{{\"ts\":\"other");
    // The item still has its earlier content, or the crash came after it was replaced.
    for stored in [&original_item, &updated_item] {
        fs::write(&item_path, &original_item)?;
        write_mutation_journal(&pm_root, "update", &updated_item, line)?;
        fs::write(&item_path, stored)?;
        fs::write(&history_path, &torn)?;
        let Err(PmRustError::CommandRefusal { context, .. }) =
            recover_mutation(&pm_root, "update", "sample-unit")
        else {
            return Err("expected a refusal beside the torn history".into());
        };
        assert_eq!(context["code"], "history_tail_incomplete");
        // Another record of the pending change would make the repeated command store it twice.
        assert_eq!(context["next_steps"].as_array().map(Vec::len), Some(2));
        assert!(!context["next_steps"].to_string().contains("--append-only"));
        assert_eq!(&fs::read_to_string(&item_path)?, stored);
        assert_eq!(fs::read_to_string(&history_path)?, torn);
        assert!(journal_path.exists());
        fs::write(&history_path, &original_history)?;
        recover_mutation(&pm_root, "update", "sample-unit")?;
        assert_eq!(fs::read_to_string(&item_path)?, updated_item);
        assert_eq!(
            fs::read_to_string(&history_path)?,
            format!("{original_history}{line}")
        );
        assert!(!journal_path.exists());
    }
    // A whole last record gets the line break it lacks.
    fs::write(&item_path, &original_item)?;
    fs::write(&history_path, original_history.trim_end())?;
    write_mutation_journal(&pm_root, "update", &updated_item, line)?;
    recover_mutation(&pm_root, "update", "sample-unit")?;
    assert_eq!(
        fs::read_to_string(&history_path)?,
        format!("{original_history}{line}")
    );
    // So does one before the record of an ordinary update.
    fs::write(&history_path, original_history.trim_end())?;
    update_with(
        &pm_root,
        &serde_json::json!({"description":"More"}),
        [None; 3],
    )?;
    let history = fs::read_to_string(&history_path)?;
    assert!(history.starts_with(&original_history));
    assert_eq!(
        history.lines().count(),
        original_history.lines().count() + 1
    );
    let updated_item = fs::read_to_string(&item_path)?;
    // An ordinary update refuses beside a torn history as well.
    fs::write(&history_path, &torn)?;
    assert!(matches!(
        update_item(
            &pm_root,
            serde_json::from_value(serde_json::json!({
                "id": "sample-unit", "title": "Next", "author": "unit-agent", "timestamp": TS
            }))?,
        ),
        Err(PmRustError::CommandRefusal { context, .. })
            if context["code"] == "history_tail_incomplete"
    ));
    assert_eq!(fs::read_to_string(&item_path)?, updated_item);
    Ok(())
}

/// A crash while the record of the transaction was written leaves a part of it, which
/// recovery continues instead of recording the change twice or refusing its own line.
#[test]
fn recovery_continues_its_own_cut_off_record() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let item_path = pm_root.join("tasks/sample-unit.toon");
    let history_path = pm_root.join("history/sample-unit.jsonl");
    let original_history = fs::read_to_string(&history_path)?;
    let updated_item = fs::read_to_string(&item_path)?.replace("Unit create", "Recovered title");
    let line = "{\"ts\":\"stub\",\"author\":\"J\u{f6}rg\"}\n";
    let complete = format!("{original_history}{line}");
    for written in 0..=line.len() {
        write_mutation_journal(&pm_root, "update", &updated_item, line)?;
        fs::write(&item_path, &updated_item)?;
        let stored = &complete.as_bytes()[..original_history.len() + written];
        fs::write(&history_path, stored)?;
        recover_mutation(&pm_root, "update", "sample-unit")?;
        assert_eq!(fs::read_to_string(&history_path)?, complete, "{written}");
    }
    Ok(())
}

/// Only a whole record or blank text may stand before the line break that is added.
#[test]
fn history_separator_judges_the_last_line() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    let path = pm_root.join("history.jsonl");
    for (text, expected) in [
        ("", Some("")),
        ("{}\n", Some("")),
        ("{}\nbroken\n", Some("")),
        ("{}", Some("\n")),
        ("{}\n {\"op\":\"update\"} ", Some("\n")),
        ("{}\n \t", Some("\n")),
        ("{}\n{", None),
        ("{}\n[]", None),
        ("{}\nnull", None),
    ] {
        fs::write(&path, text)?;
        match (
            history_append_separator(&pm_root, &path, "sample-unit", false),
            expected,
        ) {
            (Ok(separator), Some(expected)) => assert_eq!(separator, expected, "{text:?}"),
            (
                Err(PmRustError::CommandRefusal {
                    context, detail, ..
                }),
                None,
            ) => {
                assert_eq!(context["code"], "history_tail_incomplete");
                assert!(detail.contains("history-repair sample-unit --append-only"));
                assert_eq!(context["next_steps"].as_array().map(Vec::len), Some(3));
            }
            (result, _) => return Err(format!("{text:?}: {result:?}").into()),
        }
    }
    // A tracker path that no command can carry leaves the restore as the only step.
    let unnamed = pm_root.join(crate::test_native_path::non_utf8_component());
    let Err(PmRustError::CommandRefusal { context, .. }) =
        history_append_separator(&unnamed, &path, "sample-unit", false)
    else {
        return Err("expected an incomplete history".into());
    };
    assert_eq!(
        context["next_steps"],
        serde_json::json!([
            "Restore the history from version control or a backup before retrying."
        ])
    );
    fs::remove_file(&path)?;
    assert_eq!(
        history_append_separator(&pm_root, &path, "sample-unit", false)?,
        ""
    );
    // A fault that is not an absent file refuses before the item changes.
    assert!(matches!(
        history_append_separator(&pm_root, &pm_root.join("nul\0byte"), "sample-unit", false),
        Err(PmRustError::Io { .. })
    ));
    Ok(())
}

/// What the earlier state or the field rules cannot be read from refuses before the item changes.
#[test]
fn unreadable_evidence_sources_refuse_without_changes() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    create_item(&pm_root, request())?;
    let item_path = pm_root.join("tasks/sample-unit.toon");
    let fields = pm_root.join("schema/fields.json");
    let open = fs::read(&item_path)?;
    fs::create_dir_all(&fields)?;
    assert!(matches!(
        close_item(&pm_root, &pm_root, closure_request()),
        Err(PmRustError::Io { path, .. }) if path == fields
    ));
    assert_eq!(fs::read(&item_path)?, open);
    fs::remove_dir(&fields)?;
    close_item(&pm_root, &pm_root, closure_request())?;
    let closed = fs::read(&item_path)?;
    fs::write(pm_root.join("history/sample-unit.jsonl"), "damaged\n")?;
    let mutation = OwnershipItem {
        id: "sample-unit".to_owned(),
        author: "unit-agent".to_owned(),
        timestamp: Some(TS.to_owned()),
        message: None,
        force: true,
        if_available: false,
        provenance_role: None,
    };
    for start in [true, false] {
        assert!(matches!(
            lifecycle_status(&pm_root, &mutation, &crate::OwnershipOptions::default(), start),
            Err(PmRustError::CommandRefusal { context, .. })
                if context["code"] == "history_json_invalid"
        ));
        assert_eq!(fs::read(&item_path)?, closed);
    }
    Ok(())
}

/// A closure settles what an earlier status left on the item. The differential close tests
/// compare the same rules with the published CLI.
#[test]
fn closure_settles_evidence_of_an_earlier_status() -> Result<(), Box<dyn std::error::Error>> {
    let earlier = "2026-08-01T00:00:00.000Z";
    for (status, stored_mark, completed, mark) in [
        ("canceled", false, TS, None),
        ("verified", false, earlier, None),
        ("closed", true, earlier, None),
        ("open", true, earlier, Some("sample-two")),
    ] {
        let (_directory, pm_root) = root("{}")?;
        let mut document = create_item(&pm_root, request())?.item;
        fs::create_dir_all(pm_root.join("schema"))?;
        fs::write(
            pm_root.join("schema/statuses.json"),
            r#"{"statuses":[{"id":"verified","roles":["terminal_done"]}]}"#,
        )?;
        if stored_mark {
            fs::write(
                pm_root.join("schema/fields.json"),
                r#"{"fields":[{"key":"twin","metadata_key":"duplicate_of"}]}"#,
            )?;
        }
        status.clone_into(&mut document.metadata.status);
        for (key, value) in [
            ("duplicate_of", "sample-two"),
            ("close_reason", "Duplicate of sample-two"),
            ("completed_at", earlier),
        ] {
            document
                .metadata
                .extra
                .insert(key.to_owned(), serde_json::json!(value));
        }
        fs::write(
            pm_root.join("tasks/sample-unit.toon"),
            canonical_item_bytes(&document)?,
        )?;
        let mut closing = closure_request();
        closing.fields.force = true;
        let result = close_item(&pm_root, &pm_root, closing)?;
        let extra = &result.item.metadata.extra;
        assert_eq!(extra["completed_at"], completed, "{status}");
        assert_eq!(extra["close_reason"], "Done", "{status}");
        assert_eq!(
            extra.get("duplicate_of").and_then(Value::as_str),
            mark,
            "{status}"
        );
        assert_eq!(
            result
                .close_changed_fields
                .contains(&"duplicate_of".to_owned()),
            mark.is_none(),
            "{status}"
        );
    }
    Ok(())
}

/// A lock in a tracker that no command can name is still reported with its defect.
#[test]
fn lock_refusal_omits_a_command_it_cannot_carry() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    let unnamed = pm_root.join(crate::test_native_path::non_utf8_component());
    for (tracker, named) in [(&pm_root, true), (&unnamed, false)] {
        let PmRustError::OwnershipRefusal { context, .. } =
            ownership_lock_refusal(tracker, "sample-unit", 0)
        else {
            return Err("expected a lock refusal".into());
        };
        let required = context["required"].as_str().ok_or("required")?;
        assert!(required.starts_with("Wait for the owner to release the lock"));
        assert_eq!(required.contains("gc --scope locks --dry-run"), named);
    }
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
/// Covers every journal state an interrupted in-place mutation can leave.
fn mutation_recovery_repairs_completes_and_refuses_every_state()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let item_path = pm_root.join("tasks/sample-unit.toon");
    let history_path = pm_root.join("history/sample-unit.jsonl");
    let original_item = fs::read_to_string(&item_path)?;
    let original_history = fs::read_to_string(&history_path)?;
    let updated_item = original_item.replace("Unit create", "Recovered title");
    // `commit_mutation` stores ONE history line and `append_history_line` writes
    // it verbatim, so a journal carrying the whole stream makes recovery append
    // the entire history again. The line and the resulting file are separate
    // values here for that reason.
    let history_line = "{\"ts\":\"stub\",\"op\":\"update\"}\n".to_owned();
    let appended_history = format!("{original_history}{history_line}");

    // A journal whose transaction fully committed is simply removed.
    write_mutation_journal(&pm_root, "update", &updated_item, &history_line)?;
    fs::write(&item_path, &updated_item)?;
    fs::write(&history_path, &appended_history)?;
    recover_mutation(&pm_root, "update", "sample-unit")?;
    assert!(
        !pm_root
            .join("runtime/transactions/update-sample-unit.json")
            .exists()
    );

    // A journal whose halves are absent is completed from its bytes.
    write_mutation_journal(&pm_root, "update", &updated_item, &history_line)?;
    fs::remove_file(&item_path)?;
    fs::remove_file(&history_path)?;
    recover_mutation(&pm_root, "update", "sample-unit")?;
    assert_eq!(fs::read_to_string(&item_path)?, updated_item);
    // Exactly the journalled line: the stream was absent, so recovery wrote
    // only what the journal carried.
    assert_eq!(fs::read_to_string(&history_path)?, history_line);
    // Restore the pre-mutation state for the conflict cases below.
    fs::write(&item_path, &original_item)?;
    fs::write(&history_path, &original_history)?;

    // A crash before the item replace leaves the pre-mutation item in place.
    // The journal records the pre-mutation hash, so recovery recognises the
    // before-image and rolls the whole transaction forward instead of
    // blocking the identifier permanently.
    write_mutation_journal(&pm_root, "update", &updated_item, &history_line)?;
    recover_mutation(&pm_root, "update", "sample-unit")?;
    assert_eq!(fs::read_to_string(&item_path)?, updated_item);
    assert!(fs::read_to_string(&history_path)?.ends_with(&history_line));
    assert!(
        !pm_root
            .join("runtime/transactions/update-sample-unit.json")
            .exists()
    );
    fs::write(&item_path, &original_item)?;
    fs::write(&history_path, &original_history)?;

    // A crash after the item replace but before the history append leaves the
    // post-mutation item beside the pre-mutation history. Recovery recognises
    // the after-image and completes the history half instead of refusing.
    write_mutation_journal(&pm_root, "update", &updated_item, &history_line)?;
    fs::write(&item_path, &updated_item)?;
    recover_mutation(&pm_root, "update", "sample-unit")?;
    assert_eq!(fs::read_to_string(&item_path)?, updated_item);
    assert!(fs::read_to_string(&history_path)?.ends_with(&history_line));
    assert!(
        !pm_root
            .join("runtime/transactions/update-sample-unit.json")
            .exists()
    );
    fs::write(&item_path, &original_item)?;
    fs::write(&history_path, &original_history)?;

    // Foreign durable bytes that match neither the pre-mutation nor the
    // post-mutation image refuse recovery instead of being overwritten.
    write_mutation_journal(&pm_root, "update", &updated_item, &history_line)?;
    let foreign_item = original_item.replace("Unit create", "Foreign title");
    fs::write(&item_path, &foreign_item)?;
    assert!(matches!(
        recover_mutation(&pm_root, "update", "sample-unit"),
        Err(PmRustError::RecoveryConflict { .. })
    ));
    fs::write(&item_path, &original_item)?;
    let _ = fs::remove_file(
        pm_root
            .join("runtime/transactions")
            .join("update-sample-unit.json"),
    );

    // A history stream that diverged from the journal still rolls forward when
    // the item matches the before-image: the item half is the authority, and
    // the history half is append-only, so recovery replays the missing line.
    write_mutation_journal(&pm_root, "update", &updated_item, &history_line)?;
    fs::write(
        &history_path,
        format!("{original_history}{{\"foreign\":1}}\n"),
    )?;
    recover_mutation(&pm_root, "update", "sample-unit")?;
    assert_eq!(fs::read_to_string(&item_path)?, updated_item);
    assert!(fs::read_to_string(&history_path)?.ends_with(&history_line));
    fs::write(&item_path, &original_item)?;
    fs::write(&history_path, &original_history)?;

    // Invalid JSON, identity mismatches, and unknown types all refuse.
    let journal_path = pm_root
        .join("runtime/transactions")
        .join("update-sample-unit.json");
    fs::write(&journal_path, "not json")?;
    assert!(matches!(
        recover_mutation(&pm_root, "update", "sample-unit"),
        Err(PmRustError::RecoveryConflict { .. })
    ));
    write_mutation_journal(&pm_root, "update", &updated_item, &history_line)?;
    let mut mismatched: MutationJournal =
        serde_json::from_str(&fs::read_to_string(&journal_path)?)?;
    mismatched.id = "other-id".to_owned();
    fs::write(
        &journal_path,
        &serde_json::to_string(&mismatched).map_err(|error| format!("{error}"))?,
    )?;
    assert!(matches!(
        recover_mutation(&pm_root, "update", "sample-unit"),
        Err(PmRustError::RecoveryConflict { .. })
    ));
    mismatched.id = "sample-unit".to_owned();
    mismatched.item_type = "Scroll".to_owned();
    fs::write(
        &journal_path,
        &serde_json::to_string(&mismatched).map_err(|error| format!("{error}"))?,
    )?;
    assert!(matches!(
        recover_mutation(&pm_root, "update", "sample-unit"),
        Err(PmRustError::RecoveryConflict { .. })
    ));
    Ok(())
}

#[test]
/// Covers recovery replay when the item publication itself fails.
#[cfg(unix)]
fn recovery_surfaces_item_replay_publish_failures() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;

    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let item_path = pm_root.join("tasks/sample-unit.toon");
    let history_path = pm_root.join("history/sample-unit.jsonl");
    let original_history = fs::read_to_string(&history_path)?;
    let updated_item = fs::read_to_string(&item_path)?.replace("Unit create", "Recovered title");
    write_mutation_journal(&pm_root, "update", &updated_item, &original_history)?;

    // The absent item is replayable, but its storage directory refuses writes,
    // so staging the replayed document must surface as a typed IO error.
    fs::remove_file(&item_path)?;
    fs::set_permissions(pm_root.join("tasks"), fs::Permissions::from_mode(0o555))?;
    assert!(matches!(
        recover_mutation(&pm_root, "update", "sample-unit"),
        Err(PmRustError::Io { .. })
    ));
    fs::set_permissions(pm_root.join("tasks"), fs::Permissions::from_mode(0o755))?;
    Ok(())
}

#[cfg(windows)]
#[test]
fn recovery_roll_forward_refuses_a_read_shared_item_then_retries_idempotently()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::windows::fs::OpenOptionsExt;

    const FILE_SHARE_READ: u32 = 1;
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let item_path = pm_root.join("tasks/sample-unit.toon");
    let history_path = pm_root.join("history/sample-unit.jsonl");
    let journal_path = pm_root.join("runtime/transactions/update-sample-unit.json");
    let original_item = fs::read_to_string(&item_path)?;
    let original_history = fs::read_to_string(&history_path)?;
    let updated_item = original_item.replace("Unit create", "Recovered title");
    let history_line = "{\"ts\":\"stub\",\"op\":\"update\"}\n";
    write_mutation_journal(&pm_root, "update", &updated_item, history_line)?;
    // Reads still succeed, so recovery reaches replacement of the before-image.
    let held = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&item_path)?;
    let Err(PmRustError::Io { path, source }) = recover_mutation(&pm_root, "update", "sample-unit")
    else {
        return Err("read-shared item must refuse recovery replacement".into());
    };
    assert_eq!(path, item_path);
    // Replacement rename reports ERROR_ACCESS_DENIED for the read-only shared
    // handle; the removed pre-delete previously reported a sharing violation.
    assert_eq!(source.kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(source.raw_os_error(), Some(5));
    assert_eq!(fs::read_to_string(&item_path)?, original_item);
    assert_eq!(fs::read_to_string(&history_path)?, original_history);
    assert!(journal_path.is_file());
    assert_eq!(fs::read_dir(pm_root.join("tasks"))?.count(), 1);
    drop(held);
    let expected_paths = (item_path.clone(), history_path.clone());
    assert_eq!(
        recover_mutation(&pm_root, "update", "sample-unit")?,
        expected_paths
    );
    assert_eq!(
        recover_mutation(&pm_root, "update", "sample-unit")?,
        expected_paths
    );
    assert_eq!(fs::read_to_string(&item_path)?, updated_item);
    assert_eq!(
        fs::read_to_string(&history_path)?,
        format!("{original_history}{history_line}")
    );
    assert!(!journal_path.exists());
    Ok(())
}

#[test]
/// Covers recovery replay when the history stream cannot be recreated.
fn recovery_surfaces_history_replay_append_failures() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let item_path = pm_root.join("tasks/sample-unit.toon");
    let original_item = fs::read_to_string(&item_path)?;
    write_mutation_journal(&pm_root, "update", &original_item, "\"stub\": true\n")?;

    // The matching item skips its replay, but re-appending the absent history
    // stream fails because its containing directory no longer exists.
    fs::remove_dir_all(pm_root.join("history"))?;
    assert!(matches!(
        recover_mutation(&pm_root, "update", "sample-unit"),
        Err(PmRustError::Io { .. })
    ));
    Ok(())
}

#[test]
/// Covers the roll-forward arm's history append failure.
///
/// `recovery_surfaces_history_replay_append_failures` covers the
/// `item_is_after` branch's `append_history_line` error. This test covers the
/// same error in the roll-forward arm (item absent, history directory absent),
/// where `atomic_replace` succeeds but the history append cannot create its
/// file because the containing directory is gone.
fn recovery_surfaces_roll_forward_history_append_failures() -> Result<(), Box<dyn std::error::Error>>
{
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let item_path = pm_root.join("tasks/sample-unit.toon");
    let original_item = fs::read_to_string(&item_path)?;
    let updated_item = original_item.replace("Unit create", "Recovered title");
    write_mutation_journal(&pm_root, "update", &updated_item, "\"stub\": true\n")?;

    // The item is absent (roll-forward arm), and the history directory is
    // gone so `append_history_line` cannot create its file.
    fs::remove_file(&item_path)?;
    fs::remove_dir_all(pm_root.join("history"))?;
    assert!(matches!(
        recover_mutation(&pm_root, "update", "sample-unit"),
        Err(PmRustError::Io { .. })
    ));
    Ok(())
}

#[test]
/// Covers recovery cleanup when the committed journal cannot be removed.
#[cfg(unix)]
fn recovery_surfaces_journal_cleanup_failures() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;

    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let item_bytes = fs::read_to_string(pm_root.join("tasks/sample-unit.toon"))?;
    let history_bytes = fs::read_to_string(pm_root.join("history/sample-unit.jsonl"))?;
    write_mutation_journal(&pm_root, "update", &item_bytes, &history_bytes)?;

    // Both durable halves already match the journal, so only the cleanup
    // remains — and the read-only transactions directory refuses the removal.
    let transactions = pm_root.join("runtime/transactions");
    fs::set_permissions(&transactions, fs::Permissions::from_mode(0o555))?;
    assert!(matches!(
        recover_mutation(&pm_root, "update", "sample-unit"),
        Err(PmRustError::Io { .. })
    ));
    fs::set_permissions(&transactions, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

#[cfg(windows)]
#[test]
fn recovery_commits_but_retains_a_read_shared_journal_then_retries_idempotently()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::windows::fs::OpenOptionsExt;

    const FILE_SHARE_READ: u32 = 1;
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let item_path = pm_root.join("tasks/sample-unit.toon");
    let history_path = pm_root.join("history/sample-unit.jsonl");
    let journal_path = pm_root.join("runtime/transactions/update-sample-unit.json");
    let original_history = fs::read_to_string(&history_path)?;
    let updated_item = fs::read_to_string(&item_path)?.replace("Unit create", "Recovered title");
    let history_line = "{\"ts\":\"stub\",\"op\":\"update\"}\n";
    write_mutation_journal(&pm_root, "update", &updated_item, history_line)?;
    // Recovery can read the journal and publish both halves, but cannot delete it.
    let held = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&journal_path)?;
    let Err(PmRustError::Io { path, source }) = recover_mutation(&pm_root, "update", "sample-unit")
    else {
        return Err("read-shared journal must refuse recovery cleanup".into());
    };
    assert_eq!(path, journal_path);
    assert_eq!(source.raw_os_error(), Some(32));
    assert!(journal_path.is_file());
    let committed_history = format!("{original_history}{history_line}");
    assert_eq!(fs::read_to_string(&item_path)?, updated_item);
    assert_eq!(fs::read_to_string(&history_path)?, committed_history);
    drop(held);
    let expected_paths = (item_path.clone(), history_path.clone());
    assert_eq!(
        recover_mutation(&pm_root, "update", "sample-unit")?,
        expected_paths
    );
    assert_eq!(
        recover_mutation(&pm_root, "update", "sample-unit")?,
        expected_paths
    );
    assert_eq!(fs::read_to_string(&item_path)?, updated_item);
    assert_eq!(fs::read_to_string(&history_path)?, committed_history);
    assert!(!journal_path.exists());
    Ok(())
}

#[test]
/// Covers the tracker-relative path fallback for foreign absolute paths.
fn relative_to_tracker_keeps_paths_outside_the_root_absolute() {
    assert_eq!(
        relative_to_tracker(
            Path::new("/tracker"),
            Path::new("/tracker/tasks/sample-unit.toon")
        ),
        PathBuf::from("tasks/sample-unit.toon")
    );
    assert_eq!(
        relative_to_tracker(Path::new("/tracker"), Path::new("/elsewhere/a.jsonl")),
        PathBuf::from("/elsewhere/a.jsonl")
    );
}

#[test]
/// Covers the parentless defensive input-shape failure of the publisher.
fn atomic_replace_rejects_parentless_targets() {
    // The filesystem root has no parent directory component.
    assert!(matches!(
        atomic_replace(Path::new("/"), "value"),
        Err(PmRustError::InvalidCreateRequest { .. })
    ));
}

#[cfg(any(unix, windows))]
#[test]
/// Covers the non-UTF-8 defensive input-shape failure of the publisher.
fn atomic_replace_rejects_non_utf8_targets() -> Result<(), Box<dyn std::error::Error>> {
    use std::ffi::OsString;
    #[cfg(unix)]
    use std::os::unix::ffi::OsStringExt;
    #[cfg(windows)]
    use std::os::windows::ffi::OsStringExt;

    let directory = tempfile::tempdir()?;
    #[cfg(unix)]
    let non_utf8 = OsString::from_vec(b"sample-\xff.toon".to_vec());
    #[cfg(windows)]
    let non_utf8 = OsString::from_wide(&[0xD800]);
    #[cfg(windows)]
    fs::write(directory.path().join(&non_utf8), "original")?;
    assert!(matches!(
        atomic_replace(&directory.path().join(&non_utf8), "value"),
        Err(PmRustError::InvalidCreateRequest { .. })
    ));
    Ok(())
}

#[cfg(windows)]
#[test]
/// A valid NTFS filename leaves no room for the publisher's temporary suffix.
fn atomic_replace_reports_windows_temporary_name_overflow() -> Result<(), Box<dyn std::error::Error>>
{
    let directory = tempfile::tempdir()?;
    let target = directory.path().join("x".repeat(240));
    fs::write(&target, "original")?;
    let Err(PmRustError::Io { path, .. }) = atomic_replace(&target, "replacement") else {
        return Err("an oversized temporary filename must fail to open".into());
    };
    assert_eq!(path.parent(), target.parent());
    assert!(path.file_name().ok_or("missing temporary name")?.len() > 255);
    assert!(path.to_string_lossy().ends_with(".tmp"));
    assert_eq!(fs::read_to_string(&target)?, "original");
    Ok(())
}

#[cfg(windows)]
#[test]
/// An exclusive handle prevents replacing the existing target.
fn atomic_replace_reports_windows_exclusive_target_handle() -> Result<(), Box<dyn std::error::Error>>
{
    use std::os::windows::fs::OpenOptionsExt;

    let directory = tempfile::tempdir()?;
    let target = directory.path().join("sample-unit.toon");
    fs::write(&target, "original")?;
    let held = OpenOptions::new().read(true).share_mode(0).open(&target)?;
    assert!(matches!(
        atomic_replace(&target, "replacement"),
        Err(PmRustError::Io { path, .. }) if path == target
    ));
    drop(held);
    assert_eq!(fs::read_to_string(&target)?, "original");
    assert_eq!(fs::read_dir(directory.path())?.count(), 1);
    Ok(())
}

#[test]
/// Covers rename conflicts when the durable target cannot be replaced.
fn atomic_replace_surfaces_rename_conflicts() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let target_directory = directory.path().join("sample-unit.toon");
    fs::create_dir(&target_directory)?;
    assert!(matches!(
        atomic_replace(&target_directory, "value"),
        Err(PmRustError::Io { .. })
    ));
    Ok(())
}

#[test]
/// Covers typed recovery failures raised before any journal is readable.
fn recover_mutation_surfaces_unreadable_journal_and_document_paths()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    // A transaction path that cannot be a file fails the journal read.
    let transactions = pm_root.join("runtime/transactions");
    let journal_file = transactions.join("update-sample-unit.json");
    fs::create_dir(&journal_file)?;
    assert!(matches!(
        recover_mutation(&pm_root, "update", "sample-unit"),
        Err(PmRustError::Io { .. })
    ));

    // A valid journal beside an unreadable item document fails that read.
    fs::remove_dir(&journal_file)?;
    write_mutation_journal(&pm_root, "update", "intended-item\n", "{\"ts\":\"stub\"}\n")?;
    let item_path = pm_root.join("tasks/sample-unit.toon");
    fs::remove_file(&item_path)?;
    fs::create_dir(&item_path)?;
    assert!(matches!(
        recover_mutation(&pm_root, "update", "sample-unit"),
        Err(PmRustError::Io { .. })
    ));
    fs::remove_dir(&item_path)?;
    Ok(())
}

#[test]
/// Covers locate failures on unreadable and malformed stored documents.
fn locate_item_surfaces_io_and_decode_failures() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    // A malformed stored document fails strict decoding.
    fs::write(pm_root.join("tasks/sample-unit.toon"), "not: [valid\n")?;
    assert!(matches!(
        locate_item(&pm_root, "sample-unit"),
        Err(PmRustError::InvalidItemDocument { .. })
    ));
    // A directory masquerading as an item file is not a readable item. The
    // locator now mirrors the read surface and recurses into directories
    // rather than reading them, so an empty directory named `sample-unit.toon`
    // yields `ItemNotFound` instead of an IO error.
    fs::remove_file(pm_root.join("tasks/sample-unit.toon"))?;
    fs::create_dir(pm_root.join("tasks/sample-unit.toon"))?;
    assert!(matches!(
        locate_item(&pm_root, "sample-unit"),
        Err(PmRustError::ItemNotFound { .. })
    ));
    Ok(())
}

#[test]
/// Proves the recursive locator resolves an item stored in a nested folder.
fn locate_item_finds_a_nested_item() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    // Move the item into a nested folder the old 11-folder top-level probe
    // could never reach. `Workspace::read_items` finds it because it recurses;
    // `locate_item` must agree so `update`, `comment`, and `close` resolve it.
    let nested = pm_root.join("tasks/subdir");
    fs::create_dir_all(&nested)?;
    fs::rename(
        pm_root.join("tasks/sample-unit.toon"),
        nested.join("sample-unit.toon"),
    )?;
    let (found_path, document) = locate_item(&pm_root, "sample-unit")?;
    assert_eq!(found_path, nested.join("sample-unit.toon"));
    assert_eq!(document.metadata.id, "sample-unit");
    Ok(())
}

#[test]
#[cfg(unix)]
/// Proves the recursive locator skips symbolic links rather than following
/// them, matching the read surface's no-symlink invariant.
fn locate_item_skips_symbolic_links() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::symlink;
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    // Plant a symlink that looks like a toon item but points nowhere. The
    // locator must skip it (is_symlink) and still find the real item.
    symlink(
        "/nonexistent-target",
        pm_root.join("tasks/sample-symlink.toon"),
    )?;
    let (found_path, document) = locate_item(&pm_root, "sample-unit")?;
    assert_eq!(found_path, pm_root.join("tasks/sample-unit.toon"));
    assert_eq!(document.metadata.id, "sample-unit");
    // The symlink must not have been followed or read.
    assert!(!found_path.to_string_lossy().contains("symlink"));
    Ok(())
}

#[cfg(windows)]
#[test]
/// Real Windows file and directory links cannot introduce duplicate items.
fn locate_item_skips_windows_symbolic_links() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::windows::fs::{symlink_dir, symlink_file};

    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let item = pm_root.join("tasks/sample-unit.toon");
    // The file link carries the item's own filename in a sibling directory, so
    // a locator that followed file links would find a second candidate.
    let linked = pm_root.join("tasks/linked");
    fs::create_dir(&linked)?;
    if !windows_fs::symlink_created(symlink_file(&item, linked.join("sample-unit.toon")))? {
        return Ok(());
    }
    if !windows_fs::symlink_created(symlink_dir(
        pm_root.join("tasks"),
        pm_root.join("linked-items"),
    ))? {
        return Ok(());
    }
    let (found, document) = locate_item(&pm_root, "sample-unit")?;
    assert_eq!(found, item);
    assert_eq!(document.metadata.id, "sample-unit");
    Ok(())
}

#[test]
#[cfg(unix)]
/// Proves the recursive locator skips a non-file, non-directory entry.
///
/// A named pipe (FIFO) is neither a directory, a symlink, nor a regular
/// file. The `else if entry_path.is_file()` guard must evaluate to `false`
/// for it and skip it, so the real item beside it is still found. This covers
/// the `is_file() == false` branch of the locator's else-if.
fn locate_item_skips_a_non_file_entry() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::FileTypeExt;
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    // Move the real item into a nested folder.
    let nested = pm_root.join("tasks/subdir");
    fs::create_dir_all(&nested)?;
    fs::rename(
        pm_root.join("tasks/sample-unit.toon"),
        nested.join("sample-unit.toon"),
    )?;
    // Create a FIFO at the top-level path the item used to occupy. It is not
    // a directory, not a symlink, and not a regular file, so the locator's
    // `else if entry_path.is_file()` guard must evaluate to `false` and skip
    // it, then recurse into `subdir` and find the real item.
    let fifo = pm_root.join("tasks/sample-unit.toon");
    // `status()?` is Ok for a NON-ZERO exit too, so an unavailable or failing
    // mkfifo left no entry at all: the locator never evaluated its `is_file()`
    // guard against a non-file entry, the nested item was still found, and the
    // test passed while reporting coverage of a branch it had not executed.
    let created = std::process::Command::new("mkfifo").arg(&fifo).status()?;
    assert!(
        created.success(),
        "mkfifo failed; the non-file branch would not be exercised"
    );
    assert!(
        fifo.symlink_metadata()?.file_type().is_fifo(),
        "the planted entry must be a FIFO, or the is_file() guard is not the branch under test"
    );
    let (found_path, document) = locate_item(&pm_root, "sample-unit")?;
    assert_eq!(found_path, nested.join("sample-unit.toon"));
    assert_eq!(document.metadata.id, "sample-unit");
    fs::remove_file(&fifo)?;
    Ok(())
}

#[test]
/// An item moved into a nested directory after enumeration is found at its new
/// path: the stale top-level entry is skipped rather than reported.
fn locate_item_follows_an_item_moved_after_enumeration() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let tasks = pm_root.join("tasks");
    let vanished = tasks.join("sample-unit.toon");
    let nested = tasks.join("nested");
    fs::create_dir(&nested)?;
    let entries = crate::workspace::read_directory(&tasks)?;
    assert_eq!(entries.len(), 2);
    let retained = nested.join("sample-unit.toon");
    fs::rename(&vanished, &retained)?;
    assert!(!vanished.is_symlink() && !vanished.is_dir() && !vanished.is_file());
    let mut found = Vec::new();
    locate_item_entries(entries, false, "sample-unit", &mut found)?;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].0, retained);
    assert_eq!(found[0].1.metadata.id, "sample-unit");
    Ok(())
}

#[test]
#[cfg(unix)]
/// Proves the recursive locator surfaces a typed IO error when a matching
/// toon entry cannot be read.
fn locate_item_surfaces_an_unreadable_item() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    // Make the item file unreadable. `is_file()` still succeeds, but
    // `read_to_string` fails with a permission error that must surface as a
    // typed IO error rather than being silently skipped.
    let item_path = pm_root.join("tasks/sample-unit.toon");
    fs::set_permissions(&item_path, fs::Permissions::from_mode(0o000))?;
    assert!(matches!(
        locate_item(&pm_root, "sample-unit"),
        Err(PmRustError::Io { .. })
    ));
    fs::set_permissions(&item_path, fs::Permissions::from_mode(0o644))?;
    Ok(())
}

#[cfg(windows)]
#[test]
/// Metadata remains readable while an exclusive handle refuses item reads.
fn locate_item_reports_windows_exclusive_item_handle() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::windows::fs::OpenOptionsExt;

    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let item = pm_root.join("tasks/sample-unit.toon");
    let held = OpenOptions::new().read(true).share_mode(0).open(&item)?;
    assert!(item.is_file());
    assert!(matches!(
        locate_item(&pm_root, "sample-unit"),
        Err(PmRustError::Io { path, .. }) if path == item
    ));
    drop(held);
    assert!(locate_item(&pm_root, "sample-unit").is_ok());
    Ok(())
}

#[test]
/// Proves a close refuses when a stale journal holds foreign item bytes.
fn close_surfaces_a_stale_mutation_journal() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    write_mutation_journal(
        &pm_root,
        "close",
        "intended-item\n",
        "{\"ts\":\"stub\",\"op\":\"close\"}\n",
    )?;
    // Foreign item bytes that match neither the pre-mutation nor the
    // post-mutation image make recovery refuse, so the close surfaces the
    // conflict instead of overwriting the diverged stream.
    fs::write(pm_root.join("tasks/sample-unit.toon"), "foreign bytes\n")?;
    assert!(matches!(
        close_item(
            &pm_root,
            &pm_root,
            CloseItem {
                id: "sample-unit".to_owned(),
                reason: "reason".to_owned(),
                author: "unit-agent".to_owned(),
                timestamp: Some(TS.to_owned()),
                provenance_role: None,
                fields: CloseFields::default(),
                force_stale_lock: false,
            }
        ),
        Err(PmRustError::RecoveryConflict { .. })
    ));
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
/// Covers per-command settings, author, and missing-item refusals.
fn every_mutation_validates_settings_author_and_existence() -> Result<(), Box<dyn std::error::Error>>
{
    // A tracker directory without any settings file fails every surface.
    let bare = tempfile::tempdir()?;
    let empty_root = bare.path().join(".agents/pm");
    fs::create_dir_all(&empty_root)?;
    // Missing settings fail before anything else for each mutation surface.
    assert!(matches!(
        update_item(
            &empty_root,
            UpdateItem {
                id: "sample-unit".to_owned(),
                title: Some("T".to_owned()),
                description: None,
                status: None,
                priority: None,
                tags: None,
                body: None,
                author: "unit-agent".to_owned(),
                timestamp: Some(TS.to_owned()),
                message: None,
                provenance_role: None,
                force_stale_lock: false,
            }
        ),
        Err(PmRustError::Io { .. })
    ));
    assert!(matches!(
        comment_item(
            &empty_root,
            &CommentItem {
                id: "sample-unit".to_owned(),
                text: "text".to_owned(),
                author: "unit-agent".to_owned(),
                timestamp: Some(TS.to_owned()),
                message: None,
                provenance_role: None,
                force_stale_lock: false,
            }
        ),
        Err(PmRustError::Io { .. })
    ));
    assert!(matches!(
        close_item(
            &empty_root,
            &empty_root,
            CloseItem {
                id: "sample-unit".to_owned(),
                reason: "reason".to_owned(),
                author: "unit-agent".to_owned(),
                timestamp: Some(TS.to_owned()),
                provenance_role: None,
                fields: CloseFields::default(),
                force_stale_lock: false,
            }
        ),
        Err(PmRustError::Io { .. })
    ));

    // Blank authors and unknown items are refused in that order.
    let (_dropped, populated) = root(&mutation_settings(0))?;
    create_item(&populated, request())?;
    for author in ["", "   "] {
        assert!(matches!(
            comment_item(
                &populated,
                &CommentItem {
                    id: "sample-unit".to_owned(),
                    text: "text".to_owned(),
                    author: author.to_owned(),
                    timestamp: Some(TS.to_owned()),
                    message: None,
                    provenance_role: None,
                    force_stale_lock: false,
                }
            ),
            Err(PmRustError::InvalidMutationRequest { .. })
        ));
        assert!(matches!(
            close_item(
                &populated,
                &populated,
                CloseItem {
                    id: "sample-unit".to_owned(),
                    reason: "reason".to_owned(),
                    author: author.to_owned(),
                    timestamp: Some(TS.to_owned()),
                    provenance_role: None,
                    fields: CloseFields::default(),
                    force_stale_lock: false,
                }
            ),
            Err(PmRustError::InvalidMutationRequest { .. })
        ));
    }
    assert!(matches!(
        comment_item(
            &populated,
            &CommentItem {
                id: "sample-missing".to_owned(),
                text: "text".to_owned(),
                author: "unit-agent".to_owned(),
                timestamp: Some(TS.to_owned()),
                message: None,
                provenance_role: None,
                force_stale_lock: false,
            }
        ),
        Err(PmRustError::ItemNotFound { .. })
    ));
    assert!(matches!(
        close_item(
            &populated,
            &populated,
            CloseItem {
                id: "sample-missing".to_owned(),
                reason: "reason".to_owned(),
                author: "unit-agent".to_owned(),
                timestamp: Some(TS.to_owned()),
                provenance_role: None,
                fields: CloseFields::default(),
                force_stale_lock: false,
            }
        ),
        Err(PmRustError::ItemNotFound { .. })
    ));
    Ok(())
}

/// A close status outside of the schema is no setting of the published CLI and changes nothing.
#[test]
fn close_status_outside_of_the_schema_is_ignored() -> Result<(), Box<dyn std::error::Error>> {
    for value in ["", " \t\u{feff}", "shipped"] {
        let settings = serde_json::json!({"workflow":{"close_status":value}});
        let (_directory, pm_root) = root(&settings.to_string())?;
        create_item(&pm_root, request())?;
        let closed = close_item(&pm_root, &pm_root, closure_request())?;
        assert_eq!(closed.item.metadata.status, "closed");
        let receipt = closed.close_receipt.ok_or("missing close receipt")?;
        assert_eq!(receipt["status"], "closed");
        assert!(
            !receipt["warnings"]
                .to_string()
                .contains("settings_read_invalid_schema")
        );
    }
    Ok(())
}

/// Without a required reason, a closure drops the evidence of an earlier cancellation, and
/// its receipt counts what is not written again.
#[test]
fn close_without_a_reason_drops_the_evidence_of_a_cancellation()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let mut canceled = decode_item(
        &pm_root.join("tasks/sample-unit.toon"),
        &fs::read_to_string(pm_root.join("tasks/sample-unit.toon"))?,
    )?;
    canceled.metadata.status = "canceled".to_owned();
    canceled.metadata.extra.extend([
        ("close_reason".to_owned(), "not needed".into()),
        ("completed_at".to_owned(), TS.into()),
    ]);
    atomic_replace(
        &pm_root.join("tasks/sample-unit.toon"),
        &canonical_item_bytes(&canceled)?,
    )?;
    let path = pm_root.join("settings.json");
    let mut settings: Value = serde_json::from_slice(&fs::read(&path)?)?;
    settings["governance"]["require_close_reason"] = false.into();
    fs::write(&path, settings.to_string())?;
    let closed = close_item(
        &pm_root,
        &pm_root,
        CloseItem {
            reason: String::new(),
            ..closure_request()
        },
    )?;
    assert!(!closed.item.metadata.extra.contains_key("close_reason"));
    assert!(
        closed
            .close_changed_fields
            .contains(&"close_reason".to_owned())
    );
    Ok(())
}

/// Covers closing canceled items and configured custom close statuses.
#[test]
fn close_refuses_canceled_and_honors_configured_close_statuses()
-> Result<(), Box<dyn std::error::Error>> {
    // A canceled item closes under the ordinary rules since GH-1904; only a second
    // closure of the closed item is refused as terminal_state_conflict.
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let mut canceled = decode_item(
        &pm_root.join("tasks/sample-unit.toon"),
        &fs::read_to_string(pm_root.join("tasks/sample-unit.toon"))?,
    )?;
    canceled.metadata.status = "canceled".to_owned();
    let canceled_bytes = canonical_item_bytes(&canceled)?;
    atomic_replace(&pm_root.join("tasks/sample-unit.toon"), &canceled_bytes)?;
    let close = CloseItem {
        id: "sample-unit".to_owned(),
        reason: "reason".to_owned(),
        author: "unit-agent".to_owned(),
        timestamp: Some(TS.to_owned()),
        provenance_role: None,
        fields: CloseFields::default(),
        force_stale_lock: false,
    };
    assert!(
        close_item(&pm_root, &pm_root, close.clone()).is_ok(),
        "a canceled item closes"
    );
    let closed = fs::read_to_string(pm_root.join("tasks/sample-unit.toon"))?;
    assert!(closed.contains("status: closed\n"), "{closed}");
    assert!(closed.contains("close_reason: reason\n"), "{closed}");
    let Err(PmRustError::CommandRefusal { context, .. }) = close_item(&pm_root, &pm_root, close)
    else {
        return Err("a second closure must be refused".into());
    };
    assert_eq!(context["code"], "terminal_state_conflict");

    // A configured workflow close status replaces the default and gates
    // repeated closes through the same refusal path.
    let settings = r#"{"id_prefix":"sample-","item_format":"toon","locks":{"ttl_seconds":1800,"wait_ms":0},"schema":{"workflow":{"close_status":"shipped"}}}"#;
    let (_other, shipped_root) = root(settings)?;
    create_item(
        &shipped_root,
        CreateItem {
            id: "sample-unit".to_owned(),
            title: "Unit create".to_owned(),
            description: String::new(),
            item_type: "Task".to_owned(),
            status: "open".to_owned(),
            priority: 2,
            tags: Vec::new(),
            body: String::new(),
            author: "unit-agent".to_owned(),
            timestamp: Some(TS.to_owned()),
            message: None,
            provenance_role: None,
            force_stale_lock: false,
        },
    )?;
    let closed = close_item(
        &shipped_root,
        &shipped_root,
        CloseItem {
            id: "sample-unit".to_owned(),
            reason: "shipped to customers".to_owned(),
            author: "unit-agent".to_owned(),
            timestamp: Some(TS.to_owned()),
            provenance_role: None,
            fields: CloseFields::default(),
            force_stale_lock: false,
        },
    )?;
    assert_eq!(closed.item.metadata.status, "shipped");
    assert!(matches!(
        close_item(
            &shipped_root,
            &shipped_root,
            CloseItem {
                id: "sample-unit".to_owned(),
                reason: "again".to_owned(),
                author: "unit-agent".to_owned(),
                timestamp: Some(TS.to_owned()),
                provenance_role: None,
                fields: CloseFields::default(),
                force_stale_lock: false,
            }
        ),
        Err(PmRustError::CommandRefusal { .. })
    ));
    Ok(())
}

#[test]
/// Exercises single-field updates so every change-detection branch runs.
fn single_field_updates_cover_every_change_arm() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let base = || UpdateItem {
        id: "sample-unit".to_owned(),
        title: None,
        description: None,
        status: None,
        priority: None,
        tags: None,
        body: None,
        author: "unit-agent".to_owned(),
        timestamp: Some(TS.to_owned()),
        message: None,
        provenance_role: None,
        force_stale_lock: false,
    };
    let mut description_only = base();
    description_only.description = Some("Description only".to_owned());
    update_item(&pm_root, description_only)?;
    let mut priority_only = base();
    priority_only.priority = Some(0);
    update_item(&pm_root, priority_only)?;
    let mut tags_only = base();
    tags_only.tags = Some(vec!["solo".to_owned()]);
    update_item(&pm_root, tags_only)?;
    let mut body_only = base();
    body_only.body = Some("Body only".to_owned());
    let result = update_item(&pm_root, body_only)?;
    assert_eq!(result.item.body, "Body only");
    let history = fs::read_to_string(pm_root.join("history/sample-unit.jsonl"))?;
    assert!(history.contains(r#""path":"/metadata/tags""#));
    assert!(history.contains(r#""path":"/body""#));
    Ok(())
}

#[test]
/// Covers comment rows containing commas and quoted-CSV edge cases.
fn comments_with_commas_survive_canonical_row_normalization()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let text = "note, with, commas";
    comment_item(
        &pm_root,
        &CommentItem {
            id: "sample-unit".to_owned(),
            text: text.to_owned(),
            author: "unit-agent".to_owned(),
            timestamp: Some(TS.to_owned()),
            message: None,
            provenance_role: None,
            force_stale_lock: false,
        },
    )?;
    let stored = decode_item(
        &pm_root.join("tasks/sample-unit.toon"),
        &fs::read_to_string(pm_root.join("tasks/sample-unit.toon"))?,
    )?;
    let stored_text = stored
        .metadata
        .extra
        .get("comments")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    assert_eq!(stored_text, text);
    let second = comment_item(
        &pm_root,
        &CommentItem {
            id: "sample-unit".to_owned(),
            text: "second \"quoted\" note".to_owned(),
            author: "unit-agent".to_owned(),
            timestamp: Some(TS.to_owned()),
            message: None,
            provenance_role: None,
            force_stale_lock: false,
        },
    )?;
    assert_eq!(
        second
            .item
            .metadata
            .extra
            .get("comments")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(2)
    );
    Ok(())
}

#[test]
/// Covers history-append failures raised while completing a recovery.
fn mutation_recovery_surfaces_history_append_failures() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    // The journal expects to append to a history stream that is absent; the
    // stream path being a directory fails the durable append instead.
    write_mutation_journal(
        &pm_root,
        "update",
        "intended-item\n",
        "{\"ts\":\"stub\",\"op\":\"update\"}\n",
    )?;
    fs::remove_file(pm_root.join("tasks/sample-unit.toon"))?;
    fs::remove_file(pm_root.join("history/sample-unit.jsonl"))?;
    fs::create_dir(pm_root.join("history/sample-unit.jsonl"))?;
    assert!(matches!(
        recover_mutation(&pm_root, "update", "sample-unit"),
        Err(PmRustError::Io { .. })
    ));
    Ok(())
}

#[test]
/// A journal from a future encoding is refused on its version alone.
///
/// The identity guard is `version != 1 || id != id`. The id half is covered by
/// the recovery suite, so the version half was dead to the tests: a journal
/// carrying the correct id but a version this build does not understand was
/// never proven to be refused. Because `||` short circuits, only a
/// correct-id/wrong-version journal reaches that branch.
fn recovery_refuses_a_journal_whose_version_this_build_does_not_understand()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let original_item = fs::read_to_string(pm_root.join("tasks/sample-unit.toon"))?;
    let original_history = fs::read_to_string(pm_root.join("history/sample-unit.jsonl"))?;
    let appended_history = format!("{original_history}{{\"ts\":\"stub\",\"op\":\"update\"}}\n");
    write_mutation_journal(&pm_root, "update", &original_item, &appended_history)?;
    let journal_path = pm_root
        .join("runtime/transactions")
        .join("update-sample-unit.json");
    let mut journal: MutationJournal = serde_json::from_str(&fs::read_to_string(&journal_path)?)?;
    journal.version = 2;
    fs::write(
        &journal_path,
        &serde_json::to_string(&journal).map_err(|error| format!("{error}"))?,
    )?;
    assert!(matches!(
        recover_mutation(&pm_root, "update", "sample-unit"),
        Err(PmRustError::RecoveryConflict { .. })
    ));
    Ok(())
}

#[test]
/// A tabular header followed by an unindented line must leave the row branch.
///
/// The row normaliser runs only when the encoder is inside a tabular block AND
/// the line is indented. Real encoder output always indents rows after a
/// `{...}:` header, so the indentation half never ran. Ending a block with an
/// unindented key proves the guard tests indentation rather than trusting the
/// block flag alone.
fn normalize_item_bytes_leaves_the_row_path_when_a_block_line_is_unindented()
-> Result<(), Box<dyn std::error::Error>> {
    let encoded = normalize_item_bytes("comments[1]{author,text}:\nid: plain-key")?;
    assert!(
        encoded.contains("id: plain-key"),
        "the unindented key must pass through untouched, got {encoded:?}"
    );
    let row = normalize_item_bytes("comments[1]{author,text}:\n  \"safe\",plain")?;
    assert!(
        !row.contains("\"safe\""),
        "an indented row must reach the normaliser and be unquoted, got {row:?}"
    );
    Ok(())
}

#[test]
/// A quoted tabular field that survives the quote/escape filter but fails the
/// scalar-safety probe must keep its quotes.
///
/// `"true"` and `"05"` pass the strip-and-filter half (simple quotes, no
/// escapes) yet must stay quoted to match canonical encoding: `true` is a
/// boolean and `05` is numeric-like. Without this
/// case the guard-false arm of that match is never exercised.
fn normalize_row_bytes_preserves_quoted_ambiguous_scalars() {
    assert_eq!(
        normalize_row_bytes("  \"true\",plain"),
        "  \"true\",plain",
        "a quoted boolean-looking field must keep its quotes"
    );
    assert_eq!(
        normalize_row_bytes("  \"05\",plain"),
        "  \"05\",plain",
        "a numeric-like string must keep its quotes even when decoding as a string"
    );
    assert_eq!(normalize_row_bytes("  \"0.\",plain"), "  0.,plain");
}

#[test]
/// A quoted row field containing a backslash keeps its bytes verbatim.
///
/// A field is unquoted only when its content holds neither a quote nor a
/// backslash. The backslash half never ran. Unquoting an escaped value would
/// change how the canonical dialect reparses the row. Asserted directly against
/// the row normaliser: routed through a whole document, an earlier branch can
/// satisfy the assertion without the filter ever executing.
fn normalize_row_bytes_preserves_a_quoted_field_containing_a_backslash() {
    assert_eq!(
        normalize_row_bytes("  \"back\\slash\",plain"),
        "  \"back\\slash\",plain",
        "a backslash-bearing value must keep its quotes and leave its neighbour alone"
    );
    assert_eq!(
        normalize_row_bytes("  \"safe\",plain"),
        "  safe,plain",
        "a safe scalar must be unquoted, so the case above is the filter and not the shape"
    );
}

#[test]
/// A quoted field whose content still holds a quote must keep its quotes.
///
/// The unquoting filter is `!contains('"') && !contains('\\')`. Its backslash
/// half is covered above; its quote half never ran, so nothing proved that a
/// doubled inner quote survives normalisation. Unquoting `"a""b"` would emit
/// `a""b`, which the canonical dialect reparses as a different value — a silent
/// corruption of a field the encoder deliberately quoted. Asserted directly
/// against the row normaliser: routed through a whole document, an earlier
/// branch can satisfy the assertion without this filter ever executing.
fn normalize_row_bytes_preserves_a_quoted_field_containing_a_quote() {
    assert_eq!(
        normalize_row_bytes("  \"a\"\"b\",plain"),
        "  \"a\"\"b\",plain",
        "a quote-bearing value must keep its quotes and leave its neighbour alone"
    );
    assert_eq!(
        normalize_row_bytes("  \"safe\",plain"),
        "  safe,plain",
        "a safe scalar must be unquoted, so the case above is the filter and not the shape"
    );
}

#[test]
/// An unterminated quoted scalar must be refused rather than silently truncated.
///
/// `normalize_item_bytes` splits a line on `: "` and strips the closing quote.
/// If the encoder ever emits an opening quote with no closing one the strip
/// yields `None`, and the encode has to fail rather than write a document whose
/// quoting is structurally broken.
fn normalize_item_bytes_refuses_an_unterminated_quoted_scalar()
-> Result<(), Box<dyn std::error::Error>> {
    assert!(matches!(
        normalize_item_bytes("title: \"unterminated"),
        Err(PmRustError::ItemEncoding { .. })
    ));
    assert_eq!(
        normalize_item_bytes("title: \"terminated\"")?,
        "title: terminated\n"
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
/// Closes the last per-instantiation arms the unit binary never exercised on
/// its own: every `type_folder` arm, the mutation timestamp validation arms,
/// the lock retry loop, and the per-mutation refusal arms. The integration
/// binary already covers the `type_folder` arms; these direct calls keep the
/// unit binary self-sufficient so the coverage gate stays at 100 percent.
fn remaining_portable_mutation_arms_are_covered_in_the_unit_binary()
-> Result<(), Box<dyn std::error::Error>> {
    for (item_type, folder) in [
        ("Epic", "epics"),
        ("Feature", "features"),
        ("Task", "tasks"),
        ("Chore", "chores"),
        ("Issue", "issues"),
        ("Decision", "decisions"),
        ("Event", "events"),
        ("Reminder", "reminders"),
        ("Milestone", "milestones"),
        ("Meeting", "meetings"),
        ("Plan", "plans"),
    ] {
        assert_eq!(type_folder(item_type), Some(folder));
    }
    assert_eq!(type_folder("Custom"), None);

    // validate_mutation_request: a malformed timestamp reports the mutation
    // variant, and a missing timestamp resolves to the generated value.
    assert!(matches!(
        validate_mutation_request("agent", Some("not-a-timestamp")),
        Err(PmRustError::InvalidMutationRequest { .. })
    ));
    assert!(validate_mutation_request("agent", None).is_ok());

    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;

    // acquire_lock retry loop: a held lock plus a non-zero wait budget
    // exercises the sleep arm before the deadline returns the conflict.
    let held = acquire_lock(&pm_root, "sample-unit", "holder", &locks(1_800), false, 0)?;
    assert!(matches!(
        acquire_lock(
            &pm_root,
            "sample-unit",
            "challenger",
            &locks(1_800),
            false,
            40,
        ),
        Err(PmRustError::LockConflict { .. })
    ));
    drop(held);

    // update_item: a blank author (validate_mutation_request?), an unknown
    // item (recover_and_locate?), and a no-op request (no changed fields).
    assert!(matches!(
        update_item(
            &pm_root,
            UpdateItem {
                id: "sample-unit".to_owned(),
                title: Some("T".to_owned()),
                description: None,
                status: None,
                priority: None,
                tags: None,
                body: None,
                author: "  ".to_owned(),
                timestamp: Some(TS.to_owned()),
                message: None,
                provenance_role: None,
                force_stale_lock: false,
            }
        ),
        Err(PmRustError::InvalidMutationRequest { .. })
    ));
    assert!(matches!(
        update_item(
            &pm_root,
            UpdateItem {
                id: "sample-missing".to_owned(),
                title: Some("T".to_owned()),
                description: None,
                status: None,
                priority: None,
                tags: None,
                body: None,
                author: "unit-agent".to_owned(),
                timestamp: Some(TS.to_owned()),
                message: None,
                provenance_role: None,
                force_stale_lock: false,
            }
        ),
        Err(PmRustError::ItemNotFound { .. })
    ));
    assert!(matches!(
        update_item(
            &pm_root,
            UpdateItem {
                id: "sample-unit".to_owned(),
                title: None,
                description: None,
                status: None,
                priority: None,
                tags: None,
                body: None,
                author: "unit-agent".to_owned(),
                timestamp: Some(TS.to_owned()),
                message: None,
                provenance_role: None,
                force_stale_lock: false,
            }
        ),
        Err(PmRustError::InvalidMutationRequest { .. })
    ));

    // comment_item: empty text refuses before any locking.
    assert!(matches!(
        comment_item(
            &pm_root,
            &CommentItem {
                id: "sample-unit".to_owned(),
                text: "  ".to_owned(),
                author: "unit-agent".to_owned(),
                timestamp: Some(TS.to_owned()),
                message: None,
                provenance_role: None,
                force_stale_lock: false,
            }
        ),
        Err(PmRustError::InvalidMutationRequest { .. })
    ));

    // close_item: an empty closing summary refuses before any locking.
    assert!(matches!(
        close_item(
            &pm_root,
            &pm_root,
            CloseItem {
                id: "sample-unit".to_owned(),
                reason: "  ".to_owned(),
                author: "unit-agent".to_owned(),
                timestamp: Some(TS.to_owned()),
                provenance_role: None,
                fields: CloseFields::default(),
                force_stale_lock: false,
            }
        ),
        Err(PmRustError::CommandRefusal { .. })
    ));

    // comment_item: a scalar `comments` value refuses the append instead of
    // discarding the stored content. Plant the value directly in the item.
    let item_path = pm_root.join("tasks/sample-unit.toon");
    let raw = fs::read_to_string(&item_path)?;
    fs::write(&item_path, format!("{raw}comments: \"not-an-array\"\n"))?;
    assert!(matches!(
        comment_item(
            &pm_root,
            &CommentItem {
                id: "sample-unit".to_owned(),
                text: "note".to_owned(),
                author: "unit-agent".to_owned(),
                timestamp: Some(TS.to_owned()),
                message: None,
                provenance_role: None,
                force_stale_lock: false,
            }
        ),
        Err(PmRustError::InvalidMutationRequest { .. })
    ));
    Ok(())
}

#[test]
#[cfg(unix)]
/// Closes the two arms that need an unreadable directory: the create-recovery
/// `repair?` propagation when the restore write fails, and the recursive
/// locator's `read_directory` error from an unreadable nested folder.
fn remaining_unix_only_mutation_arms_are_covered_in_the_unit_binary()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;

    // recover: a present item plus a missing history half whose directory is
    // read-only makes the restore `atomic_write` fail at `repair?`, not at the
    // earlier read. The journal must be removed by the caller only on success,
    // so the error leaves the durable transaction in place for a retry.
    let (_directory, recover_root, _item, _history, journal) = completed_transaction()?;
    write_journal(&recover_root, &journal)?;
    fs::remove_file(recover_root.join("history/sample-unit.jsonl"))?;
    let history_dir = recover_root.join("history");
    fs::set_permissions(&history_dir, fs::Permissions::from_mode(0o555))?;
    assert!(matches!(
        recover(&recover_root, "sample-unit"),
        Err(PmRustError::Io { .. })
    ));
    fs::set_permissions(&history_dir, fs::Permissions::from_mode(0o755))?;

    // locate_item_recursive: an unreadable nested directory surfaces the
    // read-directory error from the recursive probe.
    let (_d2, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let nested = pm_root.join("tasks/subdir");
    fs::create_dir_all(&nested)?;
    fs::set_permissions(&nested, fs::Permissions::from_mode(0o000))?;
    assert!(matches!(
        locate_item(&pm_root, "sample-unit"),
        Err(PmRustError::Io { .. })
    ));
    fs::set_permissions(&nested, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

#[cfg(windows)]
#[test]
/// Native ACLs and sharing restrictions refuse repair and enumeration independently.
fn remaining_windows_mutation_arms_report_real_io_errors() -> Result<(), Box<dyn std::error::Error>>
{
    let (_directory, recover_root, _item, _history, journal) = completed_transaction()?;
    write_journal(&recover_root, &journal)?;
    let history = recover_root.join("history/sample-unit.jsonl");
    fs::remove_file(&history)?;
    let history_dir = recover_root.join("history");
    let mut denied_creation = windows_acl::deny_directory_access(&history_dir, "WD")?;
    assert!(fs::read_dir(&history_dir).is_ok());
    let result = recover(&recover_root, "sample-unit");
    denied_creation.restore()?;
    assert!(matches!(result, Err(PmRustError::Io { .. })));
    assert!(!history.exists());
    assert!(
        recover_root
            .join("runtime/transactions/create-sample-unit.json")
            .is_file()
    );
    recover(&recover_root, "sample-unit")?;
    assert!(history.is_file());

    let (_directory, pm_root) = root(&mutation_settings(0))?;
    create_item(&pm_root, request())?;
    let nested = pm_root.join("tasks/locked");
    fs::create_dir(&nested)?;
    let sentinel = nested.join("sentinel.txt");
    fs::write(&sentinel, "directory enumeration fixture")?;
    let held = windows_fs::exclusive_directory_handle(&nested)?;
    assert!(nested.is_dir());
    let error = fs::read_dir(&nested)
        .err()
        .ok_or("exclusively held directory listing succeeded")?;
    assert_eq!(error.raw_os_error(), Some(32), "{error:?}");
    let result = locate_item(&pm_root, "sample-unit");
    drop(held);
    assert!(matches!(result, Err(PmRustError::Io { path, .. }) if path == nested));
    assert_eq!(
        fs::read_to_string(&sentinel)?,
        "directory enumeration fixture"
    );
    assert!(locate_item(&pm_root, "sample-unit").is_ok());
    Ok(())
}

#[test]
fn windows_pending_delete_reads_as_lock_contention_not_as_a_fault() {
    // Windows keeps a deleted file in a pending-delete state until every handle
    // to it closes, and an open against a file in that state fails with
    // ERROR_ACCESS_DENIED -- surfacing in Rust as PermissionDenied, not as
    // AlreadyExists. A writer releasing its lock therefore made a concurrent
    // writer's create fail fatally instead of retrying, which is how a busy
    // lock became an aborted mutation on the Windows runner while every Unix
    // job passed.
    let Ok(scratch) = tempfile::tempdir() else {
        unreachable!("the fixture builds");
    };
    let absent = scratch.path().join("sample-absent.lock");
    for kind in [
        ErrorKind::AlreadyExists,
        ErrorKind::PermissionDenied,
        ErrorKind::NotFound,
    ] {
        assert!(
            lock_error_is_contention(&absent, &std::io::Error::from(kind)),
            "{kind:?} is a way a held or just-released lock presents itself",
        );
    }
    // Anything else is a real fault and must keep its own diagnostic rather
    // than being retried until the wait budget expires and then reported as a
    // lock conflict.
    for kind in [
        ErrorKind::InvalidInput,
        ErrorKind::OutOfMemory,
        ErrorKind::Unsupported,
    ] {
        assert!(
            !lock_error_is_contention(&absent, &std::io::Error::from(kind)),
            "{kind:?} is not contention and must not be retried as if it were",
        );
    }
    // A directory where the lock file belongs is a structural fault and a
    // permanent one. Unix reports it as AlreadyExists then IsADirectory and
    // Windows reports it as PermissionDenied, so the shape of the path has to
    // decide it -- otherwise the Windows presentation would be retried for the
    // whole wait budget and then reported as contention it is not.
    let occupied = scratch.path().join("sample-directory.lock");
    let Ok(()) = fs::create_dir(&occupied) else {
        unreachable!("the fixture builds");
    };
    for kind in [
        ErrorKind::AlreadyExists,
        ErrorKind::PermissionDenied,
        ErrorKind::NotFound,
    ] {
        assert!(
            !lock_error_is_contention(&occupied, &std::io::Error::from(kind)),
            "a directory at the lock path is a fault, not contention ({kind:?})",
        );
    }
}

#[test]
fn a_lock_path_that_cannot_be_opened_is_reported_as_contention() {
    // Drives `create_lock_file` against a path whose parent is a file rather
    // than a directory, so the open fails with `NotFound` -- the same class the
    // Windows pending-delete window produces, reached deterministically on any
    // platform. Before the fix this returned a filesystem error and killed the
    // mutation; now it is a conflict, which the caller retries inside its wait
    // budget and only then reports as a lock conflict.
    let Ok((directory, pm_root)) = root(r#"{"id_prefix":"sample-","item_format":"toon"}"#) else {
        unreachable!("the fixture builds");
    };
    let locks = pm_root.join("locks");
    let Ok(()) = fs::create_dir_all(&locks) else {
        unreachable!("the fixture builds");
    };
    let path = locks.join("sample-gone.lock");
    let Err(error) = create_lock_file(&path.join("unreachable-child"), "{}", "sample-gone") else {
        unreachable!("creating a lock beneath a non-directory cannot succeed");
    };
    assert!(
        matches!(error, PmRustError::LockConflict { .. }),
        "a vanished or unopenable lock path is contention, got {error:?}",
    );
    drop(directory);
}

/// A refused read of the lock names that defect and leaves the owner unknown.
#[cfg(unix)]
#[test]
fn unreadable_lock_is_reported_as_its_defect() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt as _;
    // No mode keeps the superuser from reading a file.
    if rustix::process::geteuid().is_root() {
        return Ok(());
    }
    let (_directory, pm_root) = root("{}")?;
    fs::create_dir_all(pm_root.join("locks"))?;
    let path = pm_root.join("locks/sample-unit.lock");
    fs::write(&path, "{}")?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000))?;
    let PmRustError::OwnershipRefusal { detail, context } =
        ownership_lock_refusal(&pm_root, "sample-unit", 0)
    else {
        return Err("expected a lock refusal".into());
    };
    assert_eq!(
        detail,
        "Item sample-unit is locked (owner unknown: lock_info_read_failed)"
    );
    assert_eq!(context["reason"], "lock_info_read_failed");
    Ok(())
}

#[cfg(unix)]
#[test]
fn unreadable_incumbent_requires_elapsed_ttl_and_force() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt as _;
    // No mode keeps the superuser from reading a file.
    if rustix::process::geteuid().is_root() {
        return Ok(());
    }
    let (_directory, pm_root) = root("{}")?;
    let lock_dir = pm_root.join("locks");
    fs::create_dir_all(&lock_dir)?;
    let path = lock_dir.join("sample-held.lock");
    fs::write(&path, "{}")?;
    let file = fs::File::options().write(true).open(&path)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000))?;
    assert!(matches!(
        acquire_lock_attempt(
            &pm_root,
            "sample-held",
            "load-agent",
            1800,
            LockReclaim::Forced,
            TS
        ),
        Err(PmRustError::LockConflict { .. })
    ));
    file.set_modified(UNIX_EPOCH)?;
    drop(file);
    assert!(matches!(
        acquire_lock_attempt(
            &pm_root,
            "sample-held",
            "load-agent",
            1800,
            LockReclaim::Automatic,
            TS
        ),
        Err(PmRustError::LockConflict { .. })
    ));
    assert!(path.exists());
    drop(acquire_lock_attempt(
        &pm_root,
        "sample-held",
        "load-agent",
        1800,
        LockReclaim::Forced,
        TS,
    )?);
    assert!(!path.exists());
    Ok(())
}

#[cfg(windows)]
#[test]
/// An exclusive second handle refuses incumbent reads until release.
fn a_windows_exclusive_incumbent_lock_is_contention() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::windows::fs::OpenOptionsExt;

    let (_directory, pm_root) = root(&mutation_settings(0))?;
    fs::create_dir_all(pm_root.join("locks"))?;
    let path = pm_root.join("locks/sample-held.lock");
    fs::write(&path, "{}\n")?;
    let held = OpenOptions::new().read(true).share_mode(0).open(&path)?;
    let error = fs::read_to_string(&path)
        .err()
        .ok_or("exclusive incumbent read succeeded")?;
    assert_eq!(error.raw_os_error(), Some(32), "{error:?}");
    assert!(lock_error_is_contention(&path, &error));
    let error = observe_incumbent(&path)
        .err()
        .ok_or("exclusive incumbent observation succeeded")?;
    assert_eq!(error.raw_os_error(), Some(32), "{error:?}");
    // Check both native contention codes without accepting other uncategorized
    // errors or hiding a structural fault at the lock path.
    let occupied = pm_root.join("locks/directory.lock");
    fs::create_dir(&occupied)?;
    for code in [32, 33] {
        let source = std::io::Error::from_raw_os_error(code);
        assert!(lock_error_is_contention(&path, &source));
        assert!(!lock_error_is_contention(&occupied, &source));
        assert!(lock_sharing_violation(&source));
    }
    // Acquisition retries a denied open because a pending delete looks the same.
    let denied = std::io::Error::from_raw_os_error(5);
    assert!(lock_error_is_contention(&path, &denied));
    assert!(!lock_sharing_violation(&denied));
    assert!(!lock_error_is_contention(
        &path,
        &std::io::Error::from_raw_os_error(34)
    ));
    assert_eq!(held.metadata()?.len(), 3);
    let outcome = acquire_lock_attempt(
        &pm_root,
        "sample-held",
        "load-agent",
        1800,
        LockReclaim::Guarded,
        TS,
    );
    assert!(
        matches!(&outcome, Err(PmRustError::LockConflict { id }) if id == "sample-held"),
        "exclusive incumbent lock must remain contention: {:?}",
        outcome.as_ref().err()
    );
    drop(held);
    assert_eq!(fs::read_to_string(&path)?, "{}\n");
    fs::remove_file(&path)?;
    let acquired = acquire_lock_attempt(
        &pm_root,
        "sample-held",
        "load-agent",
        1800,
        LockReclaim::Guarded,
        TS,
    )?;
    drop(acquired);
    Ok(())
}

/// Force does not authorize removal when an exclusive handle appears at recheck.
#[cfg(windows)]
#[test]
fn acquisition_and_recheck_preserve_exclusively_held_receipts()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::windows::fs::OpenOptionsExt as _;

    let (_directory, pm_root) = root("{}")?;
    fs::create_dir_all(pm_root.join("locks"))?;
    let path = pm_root.join("locks/sample-held.lock");
    let raw = r#"{"id":"sample-held","pid":0,"owner":"fixture","created_at":"2000-01-01T00:00:00Z","ttl_seconds":1}"#;
    fs::write(&path, raw)?;
    let incumbent = observe_incumbent(&path)?;
    let held = OpenOptions::new().read(true).share_mode(0).open(&path)?;
    assert!(matches!(
        acquire_lock_attempt(&pm_root, "sample-held", "peer", 1800, LockReclaim::Forced, TS),
        Err(PmRustError::LockConflict { id }) if id == "sample-held"
    ));
    assert!(matches!(
        replace_incumbent(&path, "replacement", "sample-held", &incumbent),
        Err(PmRustError::LockConflict { id }) if id == "sample-held"
    ));
    drop(held);
    assert_eq!(fs::read_to_string(path)?, raw);
    Ok(())
}

/// A sharing denial at either session lock observation leaves the live lease intact.
#[cfg(windows)]
#[test]
fn exclusively_held_session_lease_remains_contention() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::windows::fs::OpenOptionsExt as _;

    let (_directory, pm_root) = root("{}")?;
    let locks = pm_root.join("locks");
    fs::create_dir_all(&locks)?;
    let path = locks.join("session-state.lock");
    let raw = serde_json::json!({"id":"session-state","pid":0,"owner":"fixture",
        "created_at":TS,"ttl_seconds":1800,"token":"owner"})
    .to_string();
    fs::write(&path, &raw)?;
    let held = OpenOptions::new().read(true).share_mode(0).open(&path)?;
    let error = fs::read(&path)
        .err()
        .ok_or("exclusive session read succeeded")?;
    assert_eq!(error.raw_os_error(), Some(32));
    assert!(matches!(
        acquire_session_lock(&pm_root, 1800, || false, || TS.to_owned()),
        Err(PmRustError::LockConflict { id }) if id == "session-state"
    ));
    drop(held);
    assert_eq!(fs::read_to_string(&path)?, raw);
    fs::remove_file(&path)?;
    drop(acquire_session_lock(
        &pm_root,
        1800,
        || false,
        || TS.to_owned(),
    )?);
    assert!(!path.exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn incumbent_device_failure_preserves_the_io_error() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    fs::create_dir_all(pm_root.join("locks"))?;
    let path = pm_root.join("locks/sample-device.lock");
    let raw = r#"{"id":"sample-device","pid":0,"owner":"fixture","created_at":"2000-01-01T00:00:00Z","ttl_seconds":1}"#;
    fs::write(&path, raw)?;
    let incumbent = observe_incumbent(&path)?;
    let reader = INCUMBENT_READ.replace(|_| Err(rustix::io::Errno::IO.into()));
    let acquisition = acquire_lock_attempt(
        &pm_root,
        "sample-device",
        "peer",
        1800,
        LockReclaim::Forced,
        TS,
    );
    let recheck = replace_incumbent(&path, "replacement", "sample-device", &incumbent);
    INCUMBENT_READ.set(reader);
    let code = rustix::io::Errno::IO.raw_os_error();
    for result in [acquisition, recheck] {
        assert!(matches!(
            result,
            Err(PmRustError::Io { path: failed, source })
                if failed == path && source.raw_os_error() == Some(code)
        ));
    }
    assert_eq!(fs::read_to_string(path)?, raw);
    Ok(())
}

#[test]
fn invalid_utf8_is_an_unparseable_receipt() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    let lock_dir = pm_root.join("locks");
    fs::create_dir_all(&lock_dir)?;
    let path = lock_dir.join("sample-corrupt.lock");
    fs::write(&path, [0xff, 0xfe, 0x00])?;
    let settings = locks(1800);
    assert!(matches!(
        acquire_lock_attempt(
            &pm_root,
            "sample-corrupt",
            "load-agent",
            settings.locks.ttl_seconds,
            LockReclaim::Guarded,
            TS
        ),
        Err(PmRustError::LockConflict { .. })
    ));
    assert_eq!(fs::read(&path)?, [0xff, 0xfe, 0x00]);
    Ok(())
}

/// Exercises the public SDK while retaining a real, freshly acquired lock guard.
fn future_ownership_preserves_held_lock(
    claim: bool,
    force: bool,
    governance: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&format!(
        r#"{{"governance":{governance},"locks":{{"ttl_seconds":1800,"wait_ms":0}}}}"#
    ))?;
    create_item(&pm_root, request())?;
    let workspace = crate::Workspace::discover(&pm_root)?;
    let mut mutation = OwnershipItem {
        id: "sample-unit".to_owned(),
        author: "unit-agent".to_owned(),
        timestamp: Some(TS.to_owned()),
        message: None,
        force,
        if_available: false,
        provenance_role: None,
    };
    if !claim {
        workspace.claim(&mutation)?;
    }
    let lock_settings = locks(1800);
    let held = acquire_lock(
        workspace.pm_root(),
        &mutation.id,
        "live-holder",
        &lock_settings,
        false,
        lock_settings.locks.wait_ms,
    )?;
    let paths = [
        pm_root.join("tasks/sample-unit.toon"),
        pm_root.join("history/sample-unit.jsonl"),
        held.path.clone(),
    ];
    let before = [
        Some(fs::read(&paths[0])?),
        Some(fs::read(&paths[1])?),
        Some(fs::read(&paths[2])?),
    ];
    mutation.timestamp = Some("9999-12-31T23:59:59.999999999Z".to_owned());
    let result = if claim {
        workspace.claim(&mutation)
    } else {
        workspace.release(&mutation)
    };
    // Inspect every durable artifact while the original guard is still alive.
    // Reading the lock as an Option also exposes an illicit unlink as a mismatch.
    let after = paths.each_ref().map(|path| fs::read(path).ok());
    assert_eq!(after, before, "held-lock bytes changed: {result:?}");
    assert!(matches!(
        result,
        Err(PmRustError::InvalidMutationRequest { reason })
            if reason == "timestamp must not be in the future"
    ));
    mutation.timestamp = Some(TS.to_owned());
    let blocked = if claim {
        workspace.claim(&mutation)
    } else {
        workspace.release(&mutation)
    };
    let Err(PmRustError::OwnershipRefusal { detail, context }) = blocked else {
        return Err("a historical clock must still respect the held lock".into());
    };
    assert_eq!(
        detail,
        format!(
            "Item sample-unit is locked (owner live-holder) (owner process {})",
            if cfg!(target_os = "linux") {
                "alive"
            } else {
                "unknown"
            }
        )
    );
    assert_eq!(context["code"], "lock_conflict");
    assert_eq!(paths.each_ref().map(|path| fs::read(path).ok()), before);
    drop(held);
    assert!(
        !paths[2].exists(),
        "the original guard must retain its token"
    );
    let historical = if claim {
        workspace.claim(&mutation)?
    } else {
        workspace.release(&mutation)?
    };
    assert_eq!(historical.changed_field_count, 2);
    assert_eq!(historical.item.metadata.updated_at, TS);
    assert!(!paths[2].exists());
    Ok(())
}

#[test]
fn future_ownership_force_claim_preserves_held_lock() -> Result<(), Box<dyn std::error::Error>> {
    future_ownership_preserves_held_lock(true, true, r#"{"preset":"strict"}"#)
}

#[test]
fn future_ownership_force_release_preserves_held_lock() -> Result<(), Box<dyn std::error::Error>> {
    future_ownership_preserves_held_lock(false, true, r#"{"preset":"strict"}"#)
}

#[test]
fn future_ownership_minimal_claim_preserves_held_lock() -> Result<(), Box<dyn std::error::Error>> {
    future_ownership_preserves_held_lock(true, false, r#"{"preset":"minimal"}"#)
}

#[test]
fn future_ownership_minimal_release_preserves_held_lock() -> Result<(), Box<dyn std::error::Error>>
{
    future_ownership_preserves_held_lock(false, false, r#"{"preset":"minimal"}"#)
}

#[test]
fn future_ownership_custom_claim_preserves_held_lock() -> Result<(), Box<dyn std::error::Error>> {
    future_ownership_preserves_held_lock(
        true,
        false,
        r#"{"preset":"custom","force_required_for_stale_lock":false}"#,
    )
}

#[test]
fn future_ownership_custom_release_preserves_held_lock() -> Result<(), Box<dyn std::error::Error>> {
    future_ownership_preserves_held_lock(
        false,
        false,
        r#"{"preset":"custom","force_required_for_stale_lock":false}"#,
    )
}

#[test]
fn ownership_provenance_and_legacy_metadata_are_preserved() -> Result<(), Box<dyn std::error::Error>>
{
    let (_directory, pm_root) = root(&settings("sample-", "toon", 1800))?;
    let mut document = create_item(&pm_root, request())?.item;
    let history_path = pm_root.join("history/sample-unit.jsonl");
    let item_path = pm_root.join("tasks/sample-unit.toon");
    let mutation = OwnershipItem {
        id: "sample-unit".to_owned(),
        author: "unit-agent".to_owned(),
        timestamp: Some(TS.to_owned()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    let evidence = |document: &ItemDocument| {
        claim_activity::evidence(&history_path, document, "other", TS, 72)
    };
    assert_eq!(
        ownership_phrase(&evidence(&document), "other"),
        "assigned to other"
    );
    for (op, expected) in [
        ("update", "assigned to other"),
        ("claim", "claimed by other"),
    ] {
        fs::write(
            &history_path,
            serde_json::to_string(&serde_json::json!({
                "ts": TS, "op": op, "patch": [{"path":"/metadata/assignee","value":"other"}]
            }))?,
        )?;
        let result = evidence(&document);
        assert_eq!(ownership_phrase(&result, "other"), expected);
        assert_eq!(result["claim_activity"]["claim_age_hours"], 0);
        assert_eq!(result["claim_activity"]["stale_policy"]["stale"], false);
    }
    fs::remove_file(&history_path)?;
    assert_eq!(
        evidence(&document)["claim_activity"]["unproven_activity"],
        "claim_record_unavailable"
    );
    fs::create_dir(&history_path)?;
    assert_eq!(
        evidence(&document)["claim_activity"]["history_unreadable"],
        true
    );
    fs::remove_dir(&history_path)?;
    // A legacy assignment lacks claim_principal. Reclaim adds only that field.
    document
        .metadata
        .extra
        .insert("assignee".to_owned(), serde_json::json!("unit-agent"));
    document
        .metadata
        .extra
        .insert("claim_principal".to_owned(), Value::Null);
    assert_eq!(ownership_text(&document, "claim_principal"), "");
    fs::write(&item_path, canonical_item_bytes(&document)?)?;
    let result = ownership_item(&pm_root, &mutation, true)?;
    assert_eq!(result.changed_field_count, 1);
    // Principal-only legacy records must also be cleared by release.
    document.metadata.extra.remove("assignee");
    document.metadata.extra.insert(
        "claim_principal".to_owned(),
        serde_json::json!("unit-agent#instance"),
    );
    fs::write(&item_path, canonical_item_bytes(&document)?)?;
    let result = ownership_item(&pm_root, &mutation, false)?;
    assert_eq!(result.changed_field_count, 2);
    assert!(!result.item.metadata.extra.contains_key("claim_principal"));
    Ok(())
}

/// Lifecycle status changes apply ownership policy and clean terminal metadata.
#[test]
fn lifecycle_updates_enforce_owners_and_clear_terminal_fields()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) =
        root(r#"{"governance":{"preset":"custom","ownership_enforcement":"strict"}}"#)?;
    let mut document = create_item(&pm_root, request())?.item;
    let path = pm_root.join("tasks/sample-unit.toon");
    document.metadata.status = "closed".to_owned();
    document.metadata.extra.extend([
        ("assignee".to_owned(), serde_json::json!("owner")),
        ("closed_at".to_owned(), serde_json::json!(TS)),
        ("close_reason".to_owned(), serde_json::json!("Done")),
    ]);
    fs::write(&path, canonical_item_bytes(&document)?)?;
    let mut mutation = OwnershipItem {
        id: "sample-unit".to_owned(),
        author: "other".to_owned(),
        timestamp: Some(TS.to_owned()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    let options = crate::OwnershipOptions::default();
    let before = fs::read(&path)?;
    assert!(matches!(
        lifecycle_status(&pm_root, &mutation, &options, true),
        Err(PmRustError::OwnershipRefusal { .. })
    ));
    assert_eq!(fs::read(&path)?, before);
    mutation.force = true;
    let receipt = lifecycle_status(&pm_root, &mutation, &options, true)?;
    assert_eq!(receipt["status"], "in_progress");
    assert_eq!(receipt["changed_field_count"], 3);
    let opened = decode_item(&path, &fs::read_to_string(&path)?)?;
    assert!(!opened.metadata.extra.contains_key("close_reason"));
    fs::write(
        pm_root.join("settings.json"),
        r#"{"governance":{"preset":"custom","ownership_enforcement":"warn"}}"#,
    )?;
    mutation.force = false;
    let receipt = lifecycle_status(&pm_root, &mutation, &options, false)?;
    assert_eq!(receipt["status"], "open");
    assert_eq!(
        receipt["warnings"][0],
        "ownership_warning:assignee_conflict:sample-unit:owner"
    );
    let receipt = lifecycle_status(&pm_root, &mutation, &options, false)?;
    assert_eq!(receipt["changed_field_count"], 0);
    fs::write(
        pm_root.join("settings.json"),
        r#"{"governance":{"preset":"minimal"}}"#,
    )?;
    let receipt = lifecycle_status(&pm_root, &mutation, &options, true)?;
    assert_eq!(receipt["status"], "in_progress");
    assert!(receipt.get("warnings").is_none());
    document.metadata.status = "canceled".to_owned();
    fs::write(&path, canonical_item_bytes(&document)?)?;
    mutation.force = true;
    let receipt = lifecycle_status(&pm_root, &mutation, &options, true)?;
    assert_eq!(receipt["changed_field_count"], 3);
    assert!(receipt.get("close_reason").is_none());
    document.metadata.status = "open".to_owned();
    fs::write(&path, canonical_item_bytes(&document)?)?;
    let receipt = lifecycle_status(&pm_root, &mutation, &options, false)?;
    assert_eq!(receipt["changed_field_count"], 0);
    assert_eq!(receipt["close_reason"], "Done");
    Ok(())
}

/// Invalid clocks and held locks never alter an item before a lifecycle update.
#[test]
fn lifecycle_validation_and_lock_faults_preserve_state() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(r#"{"locks":{"wait_ms":0}}"#)?;
    create_item(&pm_root, request())?;
    let before = fs::read(pm_root.join("tasks/sample-unit.toon"))?;
    let options = crate::OwnershipOptions::default();
    let mut mutation = OwnershipItem {
        id: "sample-unit".to_owned(),
        author: "owner".to_owned(),
        timestamp: Some("2999-01-01T00:00:00Z".to_owned()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    assert!(matches!(
        lifecycle_status(&pm_root, &mutation, &options, true),
        Err(PmRustError::InvalidMutationRequest { .. })
    ));
    mutation.timestamp = Some("invalid".to_owned());
    assert!(lifecycle_status(&pm_root, &mutation, &options, true).is_err());
    mutation.timestamp = Some(TS.to_owned());
    let lock_path = pm_root.join("locks/sample-unit.lock");
    fs::create_dir_all(pm_root.join("locks"))?;
    fs::write(
        &lock_path,
        serde_json::to_string(&serde_json::json!({"author":"other", "created_at":now_iso()}))?,
    )?;
    assert!(matches!(
        lifecycle_status(&pm_root, &mutation, &options, true),
        Err(PmRustError::OwnershipRefusal { .. })
    ));
    fs::remove_file(&lock_path)?;
    fs::write(&lock_path, [0xff])?;
    assert!(matches!(
        lifecycle_status(&pm_root, &mutation, &options, true),
        Err(PmRustError::OwnershipRefusal { context, .. })
            if context["code"] == "lock_conflict"
    ));
    assert_eq!(fs::read(pm_root.join("tasks/sample-unit.toon"))?, before);
    Ok(())
}

/// Custom transitions name the allowed edges when a start is refused.
#[test]
fn lifecycle_custom_workflow_reports_allowed_edges() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(
        r#"{"governance":{"workflow_enforcement":"strict"},"schema":{"type_workflows":[{"type":"Other"},{"type":"Task","allowed_transitions":[["draft","open"]]}]}}"#,
    )?;
    create_item(&pm_root, request())?;
    let mutation = OwnershipItem {
        id: "sample-unit".to_owned(),
        author: "owner".to_owned(),
        timestamp: Some(TS.to_owned()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    let error = lifecycle_status(
        &pm_root,
        &mutation,
        &crate::OwnershipOptions::default(),
        true,
    );
    assert!(
        matches!(error, Err(PmRustError::CommandRefusal {detail, ..}) if detail.contains("draft -> open"))
    );
    fs::write(
        pm_root.join("settings.json"),
        r#"{"governance":{"workflow_enforcement":"strict"},"schema":{"type_workflows":[{"type":"Task","allowed_transitions":[["open","closed"],["draft","open"],["open","in_progress"]]}]}}"#,
    )?;
    assert_eq!(
        lifecycle_status(
            &pm_root,
            &mutation,
            &crate::OwnershipOptions::default(),
            true
        )?["status"],
        "in_progress"
    );
    assert_eq!(
        lifecycle_status(
            &pm_root,
            &mutation,
            &crate::OwnershipOptions::default(),
            true
        )?["changed_field_count"],
        0
    );
    fs::write(
        pm_root.join("settings.json"),
        r#"{"governance":{"workflow_enforcement":"strict"},"schema":{"type_workflows":[{"type":"Task","allowed_transitions":[]}]}}"#,
    )?;
    assert!(
        matches!(lifecycle_status(&pm_root, &mutation, &crate::OwnershipOptions::default(), false), Err(PmRustError::CommandRefusal {detail,..}) if detail.contains("(no transitions allowed)"))
    );
    for schema in [
        serde_json::json!({}),
        serde_json::json!({"type_workflows":[]}),
        serde_json::json!({"type_workflows":[{"type":"Task"}]}),
    ] {
        fs::write(
            pm_root.join("settings.json"),
            serde_json::to_vec(
                &serde_json::json!({"governance":{"workflow_enforcement":"strict"},"schema":schema}),
            )?,
        )?;
        assert_eq!(
            lifecycle_status(
                &pm_root,
                &mutation,
                &crate::OwnershipOptions::default(),
                true
            )?["changed_field_count"],
            0
        );
    }
    Ok(())
}

#[test]
fn ownership_preset_precedence_and_lock_payload_clock() -> Result<(), Box<dyn std::error::Error>> {
    for (preset, policy, force) in [
        ("minimal", "none", false),
        ("strict", "strict", true),
        ("default", "warn", true),
        ("custom", "strict", false),
    ] {
        let governance = OwnershipGovernance {
            preset: preset.to_owned(),
            ownership_enforcement: "strict".to_owned(),
            force_required_for_stale_lock: Some(false),
            require_close_reason: None,
        };
        assert_eq!(governance.policy(), policy);
        assert_eq!(governance.stale_requires_force(), force);
    }
    let governance = OwnershipGovernance {
        preset: "custom".to_owned(),
        ..OwnershipGovernance::default()
    };
    assert_eq!(governance.policy(), "warn");
    assert!(governance.stale_requires_force());
    assert!(ownership_lock_stale("invalid", TS, 1800));
    assert!(ownership_lock_stale("{}", TS, 1800));
    assert!(ownership_lock_stale(
        r#"{"created_at":"2000-01-01T00:00:00Z"}"#,
        TS,
        1800
    ));
    assert!(!ownership_lock_stale(
        &format!(r#"{{"created_at":"{TS}"}}"#),
        TS,
        1800
    ));
    assert!(!ownership_lock_stale(
        &format!(r#"{{"created_at":"{TS}"}}"#),
        "invalid",
        1800
    ));
    let (_directory, pm_root) = root(&settings("sample-", "toon", 1800))?;
    let request = OwnershipItem {
        id: "sample-unit".to_owned(),
        author: "unit-agent".to_owned(),
        timestamp: Some(TS.to_owned()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    assert!(matches!(
        ownership_lock_refusal(&pm_root, &request.id, 0),
        PmRustError::OwnershipRefusal { .. }
    ));
    fs::create_dir_all(pm_root.join("locks"))?;
    fs::write(
        pm_root.join("locks/sample-unit.lock"),
        format!(r#"{{"created_at":"{TS}"}}"#),
    )?;
    let error = ownership_lock_refusal(&pm_root, &request.id, 25);
    assert!(error.to_string().contains("after waiting 25ms"));
    fs::write(
        pm_root.join("locks/sample-unit.lock"),
        format!(
            r#"{{"id":"sample-unit","pid":1,"created_at":"{TS}","ttl_seconds":1800,"owner":"unit-holder"}}"#
        ),
    )?;
    let error = ownership_lock_refusal(&pm_root, &request.id, 0);
    assert!(error.to_string().contains("(owner unit-holder)"));

    Ok(())
}

#[test]
/// Structural lock faults stay I/O errors, and a held Windows lock stays contention.
fn ownership_lock_filesystem_faults_remain_faults() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&settings("sample-", "toon", 1800))?;
    create_item(&pm_root, request())?;
    fs::create_dir(pm_root.join("locks/sample-unit.lock"))?;
    let request = OwnershipItem {
        id: "sample-unit".to_owned(),
        author: "unit-agent".to_owned(),
        timestamp: Some(TS.to_owned()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    assert!(matches!(
        ownership_item(&pm_root, &request, true),
        Err(PmRustError::Io { .. })
    ));
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let lock = pm_root.join("locks/sample-unit.lock");
        fs::remove_dir(&lock)?;
        fs::write(&lock, "{}")?;
        let item = pm_root.join("tasks/sample-unit.toon");
        let history = pm_root.join("history/sample-unit.jsonl");
        let before_item = fs::read(&item)?;
        let before_history = fs::read(&history)?;
        let held = OpenOptions::new().read(true).share_mode(0).open(&lock)?;
        let result = ownership_item(&pm_root, &request, true);
        drop(held);
        assert!(matches!(
            result,
            Err(PmRustError::OwnershipRefusal { context, .. })
                if context["code"] == "lock_conflict"
                    && context["recovery"]["retry_after_ms"] == 250
        ));
        assert_eq!(fs::read(&item)?, before_item);
        assert_eq!(fs::read(&history)?, before_history);
        fs::remove_file(lock)?;
        assert_eq!(
            ownership_item(&pm_root, &request, true)?.changed_field_count,
            2
        );
        assert_eq!(fs::read_to_string(history)?.lines().count(), 2);
    }
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn ownership_refusals_and_interrupted_history_append_remain_recoverable()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(
        r#"{"governance":{"preset":"custom","ownership_enforcement":"strict"},"locks":{"wait_ms":0}}"#,
    )?;
    create_item(&pm_root, request())?;
    let mut mutation = OwnershipItem {
        id: "sample-unit".to_owned(),
        author: "unit-agent".to_owned(),
        timestamp: Some(TS.to_owned()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    let settings_path = pm_root.join("settings.json");
    let settings_bytes = fs::read(&settings_path)?;
    fs::write(&settings_path, "invalid")?;
    assert!(ownership_item(&pm_root, &mutation, true).is_err());
    fs::write(&settings_path, settings_bytes)?;
    mutation.author = " ".to_owned();
    assert!(ownership_item(&pm_root, &mutation, true).is_err());
    mutation.author = "unit-agent".to_owned();
    mutation.id = "sample-missing".to_owned();
    assert!(ownership_item(&pm_root, &mutation, true).is_err());
    mutation.id = "sample-unit".to_owned();
    let lock_path = pm_root.join("locks/sample-unit.lock");
    let active = now_iso();
    for clock in [active.as_str(), "2000-01-01T00:00:00Z"] {
        fs::write(
            &lock_path,
            format!(
                r#"{{"id":"sample-unit","pid":0,"owner":"other","created_at":"{clock}","ttl_seconds":1800}}"#
            ),
        )?;
        assert!(matches!(
            ownership_item(&pm_root, &mutation, true),
            Err(PmRustError::OwnershipRefusal { .. })
        ));
    }

    let mut timed_settings: Value = serde_json::from_slice(&fs::read(&settings_path)?)?;
    timed_settings["locks"]["wait_ms"] = serde_json::json!(25);
    fs::write(&settings_path, serde_json::to_vec(&timed_settings)?)?;
    fs::write(
        &lock_path,
        format!(
            r#"{{"id":"sample-unit","pid":0,"owner":"other","created_at":"{active}","ttl_seconds":1800}}"#
        ),
    )?;
    let error = ownership_item(&pm_root, &mutation, true);
    assert!(
        matches!(error, Err(PmRustError::OwnershipRefusal { detail, .. }) if detail.contains("after waiting"))
    );
    timed_settings["locks"]["wait_ms"] = serde_json::json!(0);
    fs::write(&settings_path, serde_json::to_vec(&timed_settings)?)?;
    fs::write(&lock_path, r#"{"created_at":"2000-01-01T00:00:00Z"}"#)?;
    mutation.force = true;
    ownership_item(&pm_root, &mutation, true)?;
    mutation.force = false;
    mutation.author = "other-agent".to_owned();
    mutation.if_available = true;
    assert_eq!(
        ownership_item(&pm_root, &mutation, true)?
            .claimed_by
            .as_deref(),
        Some("unit-agent")
    );
    mutation.if_available = false;
    let history_path = pm_root.join("history/sample-unit.jsonl");
    let history_backup = pm_root.join("history-backup.jsonl");
    fs::rename(&history_path, &history_backup)?;
    fs::create_dir(&history_path)?;
    assert!(matches!(
        ownership_item(&pm_root, &mutation, true),
        Err(PmRustError::OwnershipRefusal { context, .. })
            if context["claim_activity"]["history_unreadable"] == true
    ));
    mutation.author = "unit-agent".to_owned();
    assert!(matches!(
        ownership_item(&pm_root, &mutation, false),
        Err(PmRustError::Io { .. })
    ));
    let journal = pm_root.join("runtime/transactions/release-sample-unit.json");
    assert!(journal.exists());
    fs::remove_dir(&history_path)?;
    fs::rename(&history_backup, &history_path)?;
    ownership_item(&pm_root, &mutation, false)?;
    assert!(!journal.exists());
    assert_eq!(fs::read_to_string(history_path)?.lines().count(), 4);
    ownership_item(&pm_root, &mutation, true)?;
    assert_eq!(
        ownership_item(&pm_root, &mutation, true)?.changed_field_count,
        0
    );
    mutation.author = "other-agent".to_owned();
    assert!(matches!(
        ownership_item(&pm_root, &mutation, true),
        Err(PmRustError::OwnershipRefusal { .. })
    ));
    mutation.force = true;
    assert_eq!(
        ownership_item(&pm_root, &mutation, true)?.warnings,
        ["claim_takeover:unit-agent->other-agent"]
    );
    mutation.author = "unit-agent".to_owned();
    mutation.force = false;
    assert!(matches!(
        ownership_item(&pm_root, &mutation, false),
        Err(PmRustError::OwnershipRefusal { .. })
    ));

    timed_settings["governance"]["ownership_enforcement"] = serde_json::json!("warn");
    fs::write(&settings_path, serde_json::to_vec(&timed_settings)?)?;
    assert_eq!(
        ownership_item(&pm_root, &mutation, false)?.changed_field_count,
        2
    );
    timed_settings["governance"]["ownership_enforcement"] = serde_json::json!("strict");
    fs::write(&settings_path, serde_json::to_vec(&timed_settings)?)?;
    mutation.force = true;
    ownership_item(&pm_root, &mutation, false)?;
    let item_path = pm_root.join("tasks/sample-unit.toon");
    let mut document = decode_item(&item_path, &fs::read_to_string(&item_path)?)?;
    document.metadata.status = "in_progress".to_owned();
    document.metadata.extra.insert(
        "close_reason".to_owned(),
        serde_json::json!("fixture evidence"),
    );
    fs::write(&item_path, canonical_item_bytes(&document)?)?;
    mutation.force = false;
    assert_eq!(
        ownership_item(&pm_root, &mutation, true)?
            .close_reason
            .as_deref(),
        Some("fixture evidence")
    );
    assert_eq!(
        ownership_item(&pm_root, &mutation, false)?.warnings,
        ["released_unclaimed_in_progress"]
    );
    document.metadata.status = "closed".to_owned();
    fs::write(&item_path, canonical_item_bytes(&document)?)?;
    assert!(matches!(
        ownership_item(&pm_root, &mutation, true),
        Err(PmRustError::OwnershipRefusal { .. })
    ));
    mutation.force = true;
    ownership_item(&pm_root, &mutation, true)?;

    // Strict handoffs can clear a foreign claim through the narrow bypass.
    mutation.author = "handoff-agent".to_owned();
    mutation.force = false;
    let bypass = crate::OwnershipOptions {
        release_bypass: true,
        start: false,
        ..crate::OwnershipOptions::default()
    };
    assert_eq!(
        ownership_item_with_options(
            &pm_root,
            &mutation,
            crate::ownership::OwnershipAction::Release,
            &bypass,
            &mut || Ok(()),
            &mut |_, _| {}
        )?
        .changed_field_count,
        2
    );
    mutation.author = "unit-agent".to_owned();
    mutation.force = true;
    ownership_item(&pm_root, &mutation, true)?;
    mutation.author = "handoff-agent".to_owned();
    assert_eq!(
        ownership_item(&pm_root, &mutation, false)?.changed_field_count,
        2
    );

    Ok(())
}

/// Completion clocks reject malformed calendars and clamp month-end arithmetic.
#[test]
fn closure_completion_and_quote_boundaries() -> Result<(), Box<dyn std::error::Error>> {
    for (governance, expected) in [
        (
            serde_json::json!({"preset":"minimal","close_validation_default":"strict"}),
            "off",
        ),
        (serde_json::json!({"preset":"default"}), "warn"),
        (serde_json::json!({"preset":"strict"}), "strict"),
        (serde_json::json!({"preset":"custom"}), "warn"),
        (
            serde_json::json!({"preset":"custom","close_validation_default":"off"}),
            "off",
        ),
    ] {
        assert_eq!(
            close_mode(None, &serde_json::json!({"governance":governance}))?,
            expected
        );
    }
    assert_eq!(close_completion("now", TS)?, TS);
    for (value, expected) in [
        ("+2h", "2026-08-07T12:06:30.183Z"),
        ("+1d", "2026-08-08T10:06:30.183Z"),
        ("-1w", "2026-07-31T10:06:30.183Z"),
    ] {
        assert_eq!(close_completion(value, TS)?, expected);
    }
    assert_eq!(
        close_completion("+6m", "2026-08-31T23:30:00Z")?,
        "2027-02-28T23:30:00.000Z"
    );
    assert_eq!(
        close_completion("-1m", "2026-03-31T00:00:00Z")?,
        "2026-02-28T00:00:00.000Z"
    );
    assert!(close_completion("now", "invalid clock").is_err());
    for value in [
        "+1q",
        "+",
        "+9223372036854775807h",
        "+9223372036854775807d",
        "+9223372036854775807w",
        "+1200000000m",
        "+1m",
    ] {
        assert!(
            close_completion(value, "9999-12-31T00:00:00Z").is_err(),
            "{value}"
        );
    }
    for value in ["2026-00-01", "2026-13-01", "2026-02-30", "2026-02-00"] {
        assert!(close_calendar(value).is_err());
    }
    for (value, normalized) in [
        ("20260820", "2026-08-20"),
        ("20260820T12:00:00Z", "2026-08-20T12:00:00Z"),
        ("2024-02-29", "2024-02-29"),
        ("text-not-a-date", "text-not-a-date"),
        ("abcd-xx-yy", "abcd-xx-yy"),
        ("日付", "日付"),
    ] {
        assert_eq!(close_calendar(value)?, normalized);
    }
    for value in [
        "plain",
        "_./:@=-",
        "",
        "space token",
        "quote\"",
        "slash\\",
        "space\\ end",
        "tail \\",
        "quoted \\\" value",
        "$value",
        "`value`",
    ] {
        let rendered = crate::quote_command_arg(value);
        let args = crate::parse_command_args(&rendered).ok_or("quoted token")?;
        assert_eq!(args, [value]);
    }
    if crate::command_line::Dialect::current() == crate::command_line::Dialect::Posix {
        assert_eq!(crate::quote_command_arg("$`\\\""), "\"\\$\\`\\\\\\\"\"");
    }
    Ok(())
}

/// Session refusal diagnostics distinguish invalid payloads, expiry and live ownership.
#[test]
fn closure_session_lock_shape_diagnostics() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    fs::create_dir_all(pm_root.join("locks"))?;
    let path = pm_root.join("locks/session-state.lock");
    let valid = serde_json::json!({"id":"session-state","pid":1,"owner":"alpha","created_at":TS,"ttl_seconds":1800,"token":"owner"});
    let mut variants = vec![serde_json::json!(null), serde_json::json!([])];
    for key in ["id", "pid", "owner", "created_at", "ttl_seconds", "token"] {
        let mut value = valid.clone();
        value[key] = serde_json::json!(false);
        variants.push(value);
    }
    let mut blank = valid.clone();
    blank["token"] = serde_json::json!(" ");
    variants.push(blank);
    for value in variants {
        let raw = value.to_string();
        fs::write(&path, &raw)?;
        let error = session_lock_refusal(
            &pm_root,
            PmRustError::LockConflict {
                id: "session-state".to_owned(),
            },
            TS,
            1800,
        );
        assert!(
            matches!(error,PmRustError::CommandRefusal{detail,exit_code:4,..} if detail.contains("lock_info_invalid_shape"))
        );
        assert_eq!(fs::read_to_string(&path)?, raw);
    }
    // A receipt that is being written stays contention, as in the published writer.
    for raw in ["invalid", ""] {
        fs::write(&path, raw)?;
        assert!(
            matches!(session_lock_refusal(&pm_root,PmRustError::LockConflict{id:"session-state".to_owned()},TS,1800),PmRustError::LockConflict{id} if id == "session-state")
        );
    }
    fs::write(&path, valid.to_string())?;
    assert!(matches!(
        session_lock_refusal(
            &pm_root,
            PmRustError::LockConflict {
                id: "session-state".to_owned()
            },
            TS,
            1800
        ),
        PmRustError::LockConflict { .. }
    ));
    let mut expired = valid;
    expired["created_at"] = serde_json::json!("2000-01-01T00:00:00Z");
    expired
        .as_object_mut()
        .ok_or("lock object")?
        .shift_remove("token");
    fs::write(&path, expired.to_string())?;
    assert!(
        matches!(session_lock_refusal(&pm_root,PmRustError::LockConflict{id:"session-state".to_owned()},TS,1800),PmRustError::CommandRefusal{detail,..} if !detail.contains("lock_info_invalid"))
    );
    // A missing receipt is gate contention before the lease exists, so the
    // original conflict keeps its wait-and-retry guidance instead of a stale-lock
    // refusal that would reroute a saved claim or release to --force advice.
    fs::remove_file(&path)?;
    assert!(matches!(
        session_lock_refusal(
            &pm_root,
            PmRustError::LockConflict {
                id: "session-state".to_owned()
            },
            TS,
            1800
        ),
        PmRustError::LockConflict { .. }
    ));
    // A directory in the receipt slot is a structural read failure.
    fs::create_dir(&path)?;
    let read_error = fs::read_to_string(&path)
        .err()
        .ok_or("a directory must fail to read as a receipt")?;
    assert_ne!(read_error.kind(), std::io::ErrorKind::NotFound);
    assert!(matches!(
        session_lock_refusal(
            &pm_root,
            PmRustError::LockConflict {
                id: "session-state".to_owned()
            },
            TS,
            1800
        ),
        PmRustError::CommandRefusal { detail, .. } if detail.contains("lock_info_invalid_json")
    ));
    let io = fs::read_to_string(pm_root.join("missing-file"))
        .err()
        .ok_or("missing I/O failure")?;
    assert!(matches!(
        session_lock_refusal(&pm_root, PmRustError::Io { path, source: io }, TS, 1800),
        PmRustError::Io { .. }
    ));
    Ok(())
}

/// Resolves the duplicate target of a closure request without any other field.
fn duplicate_target(
    pm_root: &Path,
    id: &str,
    target: Option<&str>,
) -> Result<Option<String>, PmRustError> {
    let mut request = closure_request();
    request.id = id.to_owned();
    request.fields.duplicate_of = target.map(str::to_owned);
    close_duplicate(pm_root, pm_root, &request, true)
}

/// Builds a canonical closure request for real SDK storage-policy tests.
fn closure_request() -> CloseItem {
    CloseItem {
        id: "sample-unit".to_owned(),
        reason: "Done".to_owned(),
        author: "unit-agent".to_owned(),
        timestamp: Some(TS.to_owned()),
        provenance_role: None,
        force_stale_lock: false,
        fields: CloseFields::default(),
    }
}

/// A claim cannot reclaim a live close lease stamped during a historical mutation.
#[test]
fn historical_close_keeps_its_lease_while_claim_waits() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) =
        root(r#"{"governance":{"preset":"minimal"},"locks":{"ttl_seconds":1800,"wait_ms":50}}"#)?;
    create_item(
        &pm_root,
        CreateItem {
            timestamp: Some("1999-12-31T00:00:00.000Z".to_owned()),
            ..request()
        },
    )?;
    let historical = "2000-01-01T00:00:00.000Z";
    let closing = CloseItem {
        timestamp: Some(historical.to_owned()),
        ..closure_request()
    };
    let claim = OwnershipItem {
        id: closing.id.clone(),
        author: "contending-agent".to_owned(),
        timestamp: closing.timestamp.clone(),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    let path = pm_root.join("locks/sample-unit.lock");
    let item = pm_root.join("tasks/sample-unit.toon");
    let history = pm_root.join("history/sample-unit.jsonl");
    let before = (fs::read(&item)?, fs::read(&history)?);
    thread::scope(|scope| -> Result<(), Box<dyn std::error::Error>> {
        let (ready, acquired) = std::sync::mpsc::channel();
        let (resume, paused) = std::sync::mpsc::channel::<()>();
        let root = &pm_root;
        let writer = scope.spawn(move || {
            AFTER_ITEM_READ.set(Some(Box::new(move || {
                let _ = ready.send(());
                let _ = paused.recv();
            })));
            close_item(root, root, closing)
        });
        let checked = (|| -> Result<(), Box<dyn std::error::Error>> {
            acquired.recv_timeout(Duration::from_secs(10))?;
            let lease = fs::read_to_string(&path)?;
            let contention = ownership_item(&pm_root, &claim, true);
            assert!(
                matches!(contention, Err(PmRustError::OwnershipRefusal { context, .. }) if context["code"] == "lock_conflict"),
                "the contender must honor the live lease"
            );
            assert!(!ownership_lock_stale(&lease, &now_iso(), 1_800));
            assert_eq!(fs::read_to_string(&path)?, lease);
            assert_eq!((fs::read(&item)?, fs::read(&history)?), before);
            Ok(())
        })();
        drop(resume);
        let result = writer.join().map_err(|_| "close writer panicked")??;
        checked?;
        assert_eq!(result.item.metadata.updated_at, historical);
        assert_eq!(result.item.metadata.status, "closed");
        assert!(!path.exists());
        Ok(())
    })?;
    let bytes = fs::read_to_string(history)?;
    let record: Value = crate::strict_json::from_str(bytes.lines().last().ok_or("close history")?)?;
    assert_eq!(record["ts"], historical);
    assert_eq!(record["op"], "close");
    let records: Vec<Value> = bytes
        .lines()
        .map(crate::strict_json::from_str)
        .collect::<Result<_, _>>()?;
    assert_eq!(records.len(), 2);
    assert_eq!(record["before_hash"], records[0]["after_hash"]);
    Ok(())
}

/// A successor can reclaim an expired close without letting the old writer publish.
#[test]
fn reclaimed_close_cannot_overwrite_successor() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(r#"{"governance":{"preset":"minimal"}}"#)?;
    create_item(&pm_root, request())?;
    let owner_path = pm_root.join("locks/sample-unit.lock");
    let after_read_root = pm_root.clone();
    let (saved, committed) = std::sync::mpsc::channel();
    AFTER_ITEM_READ.set(Some(Box::new(move || {
        let successor = (|| -> Result<String, Box<dyn std::error::Error>> {
            let mut lease: Value = crate::strict_json::from_slice(&fs::read(&owner_path)?)?;
            lease["created_at"] = serde_json::json!("2000-01-01T00:00:00.000Z");
            fs::write(&owner_path, lease.to_string())?;
            let result = close_item(
                &after_read_root,
                &after_read_root,
                CloseItem {
                    reason: "Successor decision".to_owned(),
                    ..closure_request()
                },
            )?;
            Ok(result.after_hash)
        })();
        assert!(saved.send(successor).is_ok());
    })));
    assert!(matches!(
        close_item(&pm_root, &pm_root, closure_request()),
        Err(PmRustError::LockConflict { id }) if id == "sample-unit"
    ));
    let successor = committed.recv_timeout(Duration::from_secs(1))??;
    let workspace = crate::Workspace::discover(&pm_root)?;
    assert_eq!(
        workspace.get("sample-unit")?.metadata.extra["close_reason"],
        "Successor decision"
    );
    let bytes = fs::read_to_string(pm_root.join("history/sample-unit.jsonl"))?;
    let records: Vec<Value> = bytes
        .lines()
        .map(crate::strict_json::from_str)
        .collect::<Result<_, _>>()?;
    assert_eq!(records.len(), 2);
    assert_eq!(records[1]["before_hash"], records[0]["after_hash"]);
    assert_eq!(records[1]["after_hash"], successor);
    assert!(
        !pm_root
            .join("runtime/transactions/close-sample-unit.json")
            .exists()
    );
    Ok(())
}

/// A successor collection commit survives the displaced writer and its later retry.
#[test]
fn reclaimed_collection_reloads_after_fenced_publish_refusal()
-> Result<(), Box<dyn std::error::Error>> {
    let (directory, pm_root) =
        root(r#"{"governance":{"preset":"minimal"},"locks":{"ttl_seconds":1}}"#)?;
    let created = create_item(&pm_root, request())?;
    let workspace = crate::Workspace::discover(&pm_root)?;
    let operation = |path: &str| crate::CollectionOptions {
        author: "fixture".to_owned(),
        timestamp: Some(TS.to_owned()),
        add: vec![path.to_owned()],
        ..crate::CollectionOptions::default()
    };
    let first = operation("first.rs");
    let successor = operation("successor.rs");
    let interposed_root = pm_root.clone();
    let interposed_workspace = workspace.clone();
    let interposed_cwd = directory.path().to_owned();
    let (saved, committed) = std::sync::mpsc::channel();
    AFTER_ITEM_READ.set(Some(Box::new(move || {
        let result = (|| -> Result<_, Box<dyn std::error::Error>> {
            let path = interposed_root.join("locks/sample-unit.lock");
            let mut lease: Value = crate::strict_json::from_slice(&fs::read(&path)?)?;
            lease["created_at"] = serde_json::json!("2000-01-01T00:00:00.000Z");
            fs::write(path, lease.to_string())?;
            Ok(interposed_workspace.collection(
                "sample-unit",
                "files",
                &successor,
                &interposed_cwd,
            )?)
        })();
        assert!(saved.send(result).is_ok());
    })));
    assert!(matches!(
        workspace.collection("sample-unit", "files", &first, directory.path()),
        Err(PmRustError::LockConflict { id }) if id == "sample-unit"
    ));
    let successor = committed.recv_timeout(Duration::from_secs(1))??;
    assert_eq!(successor["files"][0]["path"], "successor.rs");
    assert_eq!(
        workspace.get("sample-unit")?.metadata.extra["files"],
        successor["files"]
    );
    let history = pm_root.join("history/sample-unit.jsonl");
    assert_eq!(fs::read_to_string(&history)?.lines().count(), 2);
    let retried = workspace.collection("sample-unit", "files", &first, directory.path())?;
    assert_eq!(retried["mutation_receipt"]["changed_count"], 1);
    let stored = workspace.get("sample-unit")?.metadata.extra["files"].clone();
    assert_eq!(stored.as_array().map(Vec::len), Some(2));
    assert_eq!(stored[0]["path"], "first.rs");
    assert_eq!(stored[1]["path"], "successor.rs");
    let records: Vec<Value> = fs::read_to_string(history)?
        .lines()
        .map(crate::strict_json::from_str)
        .collect::<Result<_, _>>()?;
    assert_eq!(records.len(), 3);
    assert_eq!(records[1]["before_hash"], created.after_hash);
    assert_eq!(records[2]["before_hash"], records[1]["after_hash"]);
    assert_eq!(records[1]["ts"], TS);
    assert_eq!(records[2]["ts"], TS);
    assert!(
        !pm_root
            .join("runtime/transactions/files_add-sample-unit.json")
            .exists()
    );
    Ok(())
}

/// A stale scalar or lifecycle writer cannot overwrite a successor's claim.
#[test]
fn displaced_scalar_and_lifecycle_writers_preserve_successor()
-> Result<(), Box<dyn std::error::Error>> {
    for operation in ["update", "comment", "lifecycle"] {
        let (_directory, pm_root) = root(&settings("sample-", "toon", 1800))?;
        create_item(&pm_root, request())?;
        let workspace = crate::Workspace::discover(&pm_root)?;
        let successor = OwnershipItem {
            id: "sample-unit".into(),
            author: "successor".into(),
            timestamp: Some(TS.into()),
            message: None,
            force: true,
            if_available: false,
            provenance_role: None,
        };
        let displaced = OwnershipItem {
            author: "unit-agent".into(),
            ..successor.clone()
        };
        let interposed_workspace = workspace.clone();
        let lock_path = pm_root.join("locks/sample-unit.lock");
        let (send, receive) = std::sync::mpsc::channel();
        AFTER_ITEM_READ.set(Some(Box::new(move || {
            let reclaimed = (|| -> Result<(), Box<dyn std::error::Error>> {
                let mut lease: Value = crate::strict_json::from_slice(&fs::read(&lock_path)?)?;
                lease["created_at"] = serde_json::json!("2000-01-01T00:00:00.000Z");
                fs::write(&lock_path, lease.to_string())?;
                interposed_workspace.claim(&successor)?;
                Ok(())
            })();
            assert!(send.send(reclaimed).is_ok());
        })));
        let result = match operation {
            "update" => {
                let update = serde_json::from_value(serde_json::json!({
                    "id":displaced.id,"author":displaced.author,"title":"Displaced","timestamp":TS
                }))?;
                workspace.update(update).map(|_| ())
            }
            "comment" => {
                let comment = serde_json::from_value(serde_json::json!({
                    "id":displaced.id,"author":displaced.author,"text":"Displaced","timestamp":TS
                }))?;
                workspace.comment(&comment).map(|_| ())
            }
            _ => lifecycle_status(
                &pm_root,
                &displaced,
                &crate::OwnershipOptions::default(),
                true,
            )
            .map(|_| ()),
        };
        receive.recv_timeout(Duration::from_secs(1))??;
        assert!(
            matches!(result, Err(PmRustError::LockConflict { id }) if id == "sample-unit"),
            "{operation}"
        );
        let item = workspace.get("sample-unit")?;
        assert_eq!(item.metadata.title, "Unit create");
        assert_eq!(item.metadata.status, "open");
        assert_eq!(item.metadata.extra["assignee"], "successor");
        assert!(!item.metadata.extra.contains_key("comments"));
        assert_eq!(
            fs::read_to_string(pm_root.join("history/sample-unit.jsonl"))?
                .lines()
                .count(),
            2
        );
    }
    Ok(())
}

/// A pause update remains saved when the following release hits the recovery fence.
#[test]
fn pause_reports_release_conflict_after_status_is_saved() -> Result<(), Box<dyn std::error::Error>>
{
    let (_directory, pm_root) = root("{}")?;
    let mut item = request();
    item.status = "in_progress".into();
    create_item(&pm_root, item)?;
    let workspace = crate::Workspace::discover(&pm_root)?;
    let request = OwnershipItem {
        id: "sample-unit".into(),
        author: "unit-agent".into(),
        timestamp: Some(TS.into()),
        message: None,
        force: true,
        if_available: false,
        provenance_role: None,
    };
    workspace.claim(&request)?;
    let locks = pm_root.join("locks");
    let (send, receive) = std::sync::mpsc::channel();
    AFTER_ITEM_READ.set(Some(Box::new(move || {
        BEFORE_FENCED_RECOVERY.set(Some(Box::new(move || {
            assert!(
                send.send(acquire_cleanup_gate(&locks, "sample-unit", 1800))
                    .is_ok()
            );
        })));
    })));
    let outcome = workspace.pause_task(&request, &crate::OwnershipOptions::default());
    let _gate = receive.recv_timeout(Duration::from_secs(1))??;
    let Err(PmRustError::CommandRefusal {
        context, exit_code, ..
    }) = outcome
    else {
        return Err("expected a partial pause refusal".into());
    };
    assert_eq!(exit_code, 4);
    assert_eq!(context["code"], "lock_conflict");
    assert_eq!(context["completed_step"], "update");
    let saved = workspace.get("sample-unit")?;
    assert_eq!(saved.metadata.status, "open");
    assert_eq!(saved.metadata.extra["assignee"], "unit-agent");
    let history = fs::read_to_string(pm_root.join("history/sample-unit.jsonl"))?;
    let entries: Vec<_> = history.lines().collect();
    assert_eq!(entries.len(), 3);
    let last: Value = crate::strict_json::from_str(entries[2])?;
    assert_eq!(last["op"], "update");
    Ok(())
}

/// Releasing after close preserves a same-principal update committed between the steps.
#[test]
fn release_after_close_uses_the_locked_revision_timestamp() -> Result<(), Box<dyn std::error::Error>>
{
    let (_directory, pm_root) = root("{}")?;
    let workspace = crate::Workspace::discover(&pm_root)?;
    create_item(&pm_root, request())?;
    let closing = closure_request();
    let owner = OwnershipItem {
        id: closing.id.clone(),
        author: closing.author.clone(),
        timestamp: Some(TS.to_owned()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    workspace.claim(&owner)?;
    let closed = workspace.close(closing)?;
    assert_eq!(closed.item.metadata.updated_at, TS);
    let newer = "2026-10-14T12:34:56.789Z";
    workspace.update(serde_json::from_value(serde_json::json!({
        "id": owner.id,
        "author": owner.author,
        "timestamp": newer,
        "title": "Intervening title"
    }))?)?;
    let released =
        workspace.release_after_close_with_options(&owner, &crate::OwnershipOptions::default())?;
    assert_eq!(released.item.metadata.updated_at, newer);
    assert_eq!(released.item.metadata.title, "Intervening title");
    assert!(!released.item.metadata.extra.contains_key("assignee"));
    let history = fs::read_to_string(pm_root.join("history/sample-unit.jsonl"))?;
    let entry: Value =
        crate::strict_json::from_str(history.lines().last().ok_or("release history")?)?;
    assert_eq!(entry["op"], "release");
    assert_eq!(entry["ts"], newer);

    let item_path = pm_root.join("tasks/sample-unit.toon");
    let history_path = pm_root.join("history/sample-unit.jsonl");
    let mut legacy = released.item.clone();
    for timestamp in ["2026-10-14T12:34:56.789+01:00", "2026-10-14"] {
        legacy.metadata.updated_at = timestamp.into();
        let item_bytes = canonical_item_bytes(&legacy)?;
        fs::write(&item_path, &item_bytes)?;
        let error = workspace
            .release_after_close_with_options(&owner, &crate::OwnershipOptions::default())
            .err()
            .ok_or("expected a refusal for the later stored timestamp")?;
        assert!(error.to_string().contains("UTC RFC 3339"), "{error}");
        assert_eq!(fs::read_to_string(&item_path)?, item_bytes);
        assert_eq!(fs::read_to_string(&history_path)?, history);
    }
    fs::write(&item_path, canonical_item_bytes(&released.item)?)?;
    let same_revision = workspace.release_after_close_with_options(
        &OwnershipItem {
            timestamp: Some(newer.to_owned()),
            ..owner
        },
        &crate::OwnershipOptions::default(),
    )?;
    assert_eq!(same_revision.item.metadata.updated_at, newer);
    Ok(())
}

/// A future collection edit can coexist with the independently validated release clock.
#[test]
fn release_after_close_preserves_a_future_collection_revision()
-> Result<(), Box<dyn std::error::Error>> {
    let (directory, pm_root) = root("{}")?;
    let workspace = crate::Workspace::discover(&pm_root)?;
    create_item(&pm_root, request())?;
    let closing = closure_request();
    let release = OwnershipItem {
        id: closing.id.clone(),
        author: closing.author.clone(),
        timestamp: Some(TS.to_owned()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    let options = crate::OwnershipOptions::default();
    workspace.claim(&release)?;
    workspace.close(closing)?;
    let future = "9999-01-01T00:00:00Z";
    workspace.collection(
        &release.id,
        "files",
        &crate::CollectionOptions {
            author: release.author.clone(),
            timestamp: Some(future.to_owned()),
            add: vec!["source.rs".to_owned()],
            ..Default::default()
        },
        directory.path(),
    )?;
    let before = workspace.get(&release.id)?;
    assert_eq!(before.metadata.updated_at, future);
    let error = workspace
        .release_after_close_with_options(
            &OwnershipItem {
                timestamp: Some(future.to_owned()),
                ..release.clone()
            },
            &options,
        )
        .err()
        .ok_or("caller-supplied future release clock must be rejected")?;
    assert!(error.to_string().contains("must not be in the future"));
    assert_eq!(workspace.get(&release.id)?, before);

    let saved = workspace.release_after_close_with_options(&release, &options)?;
    assert_eq!(saved.item.metadata.updated_at, future);
    assert_eq!(
        saved.item.metadata.extra["files"],
        before.metadata.extra["files"]
    );
    assert!(!saved.item.metadata.extra.contains_key("assignee"));
    let session = fs::read_to_string(pm_root.join("runtime/session.json"))?;
    assert!(!session.contains("sample-unit"));
    Ok(())
}

/// The composed release refuses at the recovery fence and can be retried alone.
#[test]
fn release_fence_conflict_preserves_completed_close() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    let workspace = crate::Workspace::discover(&pm_root)?;
    create_item(&pm_root, request())?;
    let closing = closure_request();
    let claim = OwnershipItem {
        id: closing.id.clone(),
        author: closing.author.clone(),
        timestamp: Some(TS.to_owned()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    let options = crate::OwnershipOptions::default();
    workspace.claim(&claim)?;
    workspace.close(closing)?;
    let history = pm_root.join("history/sample-unit.jsonl");
    let before = fs::read_to_string(&history)?;
    let session = pm_root.join("runtime/session.json");
    let workset = fs::read_to_string(&session)?;
    assert!(workset.contains(r#""active_item_ids":["sample-unit"]"#));
    let locks = pm_root.join("locks");
    let (held, observed) = std::sync::mpsc::channel();
    BEFORE_FENCED_RECOVERY.set(Some(Box::new(move || {
        assert!(
            held.send(acquire_cleanup_gate(&locks, "sample-unit", 1800))
                .is_ok()
        );
    })));
    let result = workspace.release_after_close_with_options(&claim, &options);
    let gate = observed.recv_timeout(Duration::from_secs(1))??;
    assert!(matches!(result, Err(PmRustError::LockConflict { id }) if id == "sample-unit"));
    assert_eq!(fs::read_to_string(&history)?, before);
    assert_eq!(fs::read_to_string(&session)?, workset);
    assert_eq!(workspace.get("sample-unit")?.metadata.status, "closed");

    drop(gate);
    let released = workspace.release_after_close_with_options(&claim, &options)?;
    assert_eq!(released.item.metadata.updated_at, TS);
    assert!(!fs::read_to_string(session)?.contains("sample-unit"));
    let after = fs::read_to_string(history)?;
    let mut appended = after
        .strip_prefix(&before)
        .ok_or("close history changed")?
        .lines();
    let release: Value = crate::strict_json::from_str(appended.next().ok_or("release event")?)?;
    assert_eq!(release["op"], "release");
    assert!(appended.next().is_none());
    Ok(())
}

/// Displaced writers leave the successor's pending history entry alone.
#[test]
fn reclaimed_item_lease_cannot_replay_successor_journal() -> Result<(), Box<dyn std::error::Error>>
{
    for operation in ["close", "claim", "files"] {
        let (_temp, pm_root) = root(r#"{"governance":{"preset":"minimal"}}"#)?;
        create_item(&pm_root, request())?;
        let item = pm_root.join("tasks/sample-unit.toon");
        let history = pm_root.join("history/sample-unit.jsonl");
        let journal = pm_root.join("runtime/transactions/update-sample-unit.json");
        let history_before = fs::read(&history)?;
        let interposed_root = pm_root.clone();
        let after_item = fs::read_to_string(&item)?.replace("Unit create", "Successor title");
        let successor_entry = "{\"op\":\"update\"}\n";
        let written_item = after_item.clone();
        let (saved, observed) = std::sync::mpsc::channel();
        BEFORE_FENCED_RECOVERY.set(Some(Box::new(move || {
            let result = (|| -> Result<_, Box<dyn std::error::Error>> {
                let lease_path = interposed_root.join("locks/sample-unit.lock");
                let mut lease: Value = crate::strict_json::from_slice(&fs::read(&lease_path)?)?;
                lease["created_at"] = serde_json::json!("2000-01-01T00:00:00.000Z");
                fs::write(lease_path, lease.to_string())?;
                let successor = acquire_lock(
                    &interposed_root,
                    "sample-unit",
                    "successor",
                    &locks(1800),
                    true,
                    0,
                )?;
                write_mutation_journal(&interposed_root, "update", &written_item, successor_entry)?;
                fs::write(interposed_root.join("tasks/sample-unit.toon"), written_item)?;
                Ok(successor)
            })();
            assert!(saved.send(result).is_ok());
        })));
        let result = match operation {
            "close" => close_item(&pm_root, &pm_root, closure_request()).map(|_| ()),
            "claim" => ownership_item(
                &pm_root,
                &OwnershipItem {
                    id: "sample-unit".to_owned(),
                    author: "fixture".to_owned(),
                    timestamp: Some(TS.to_owned()),
                    message: None,
                    force: false,
                    if_available: false,
                    provenance_role: None,
                },
                true,
            )
            .map(|_| ()),
            _ => crate::Workspace::discover(&pm_root)?
                .collection(
                    "sample-unit",
                    "files",
                    &crate::CollectionOptions {
                        author: "fixture".to_owned(),
                        add: vec!["source.rs".to_owned()],
                        ..crate::CollectionOptions::default()
                    },
                    &pm_root,
                )
                .map(|_| ()),
        };
        let successor = observed.recv_timeout(Duration::from_secs(1))??;
        assert!(matches!(result, Err(PmRustError::LockConflict { id }) if id == "sample-unit"));
        assert!(journal.is_file());
        assert_eq!(fs::read_to_string(&item)?, after_item);
        assert_eq!(fs::read(&history)?, history_before);
        recover_fenced_item(&pm_root, "update", "sample-unit", &successor, 1800)?;
        assert!(!journal.exists());
        assert_eq!(
            fs::read(&history)?,
            [history_before.as_slice(), successor_entry.as_bytes()].concat()
        );
    }
    Ok(())
}

/// The acquisition loop consumes its bounded wait before reporting a live conflict.
#[test]
fn contended_item_acquisition_waits_before_refusing() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    let _owner = acquire_lock(&pm_root, "sample-unit", "writer", &locks(1800), false, 0)?;
    let started = std::time::Instant::now();
    assert!(matches!(
        acquire_lock(&pm_root, "sample-unit", "other", &locks(1800), false, 25),
        Err(PmRustError::LockConflict { .. })
    ));
    assert!(started.elapsed() >= Duration::from_millis(25));
    Ok(())
}

/// An item writer already holding the lease retries a contended publication fence.
#[test]
fn item_publication_uses_the_mutation_lock_wait_budget() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    let owner = acquire_lock(&pm_root, "sample-unit", "writer", &locks(1800), false, 2000)?;
    let gate = acquire_cleanup_gate(&pm_root.join("locks"), "sample-unit", 1800)?;
    TRANSIENT_ITEM_GATE.set(Some(gate));
    // Inject the retry decision: the first attempt observes contention and the
    // next attempt must succeed once the gate is released. A wall-clock budget
    // would fail the test whenever the CI thread is descheduled past the
    // deadline even though the gate is already free.
    let budget = std::cell::Cell::new(1_u8);
    inject_publication_retry(move || {
        let remaining = budget.get();
        budget.set(remaining.saturating_sub(1));
        remaining > 0
    });
    let _fence = fence_item(&pm_root, "sample-unit", &owner, 1800)?;
    assert!(TRANSIENT_ITEM_GATE.take().is_none());
    Ok(())
}

/// A copied receipt cannot authorize publication through a different owner file.
#[test]
fn item_publication_rejects_replaced_file_with_same_receipt()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    let lock = acquire_lock(&pm_root, "sample-unit", "alpha", &locks(1800), false, 0)?;
    fs::rename(&lock.path, lock.path.with_extension("prior"))?;
    fs::write(&lock.path, &lock.raw)?;
    assert!(matches!(
        fence_item(&pm_root, "sample-unit", &lock, 1800),
        Err(PmRustError::LockConflict { .. })
    ));
    Ok(())
}

/// A close by the holder itself reports no released claim, and a repeat close binds its retry.
#[test]
fn close_reports_foreign_claims_and_binds_terminal_retries()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    create_item(&pm_root, request())?;
    let holder = OwnershipItem {
        id: "sample-unit".to_owned(),
        author: "unit-agent".to_owned(),
        timestamp: Some(TS.to_owned()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    ownership_item_with_options(
        &pm_root,
        &holder,
        crate::ownership::OwnershipAction::Claim,
        &crate::OwnershipOptions::default(),
        &mut || Ok(()),
        &mut |_, _| {},
    )?;
    let own = close_item(&pm_root, &pm_root, closure_request())?;
    let receipt = own.close_receipt.ok_or("receipt")?;
    assert!(receipt.get("released_claim").is_none());
    assert!(receipt["warnings"].as_array().is_none_or(|warnings| {
        warnings.iter().all(|warning| {
            !warning
                .as_str()
                .is_some_and(|text| text.starts_with("claim_released:"))
        })
    }));
    let hash =
        crate::history::document_hash(&crate::history::OrderedDocument::from_document(&own.item));
    match close_item(&pm_root, &pm_root, closure_request()) {
        Err(PmRustError::CommandRefusal { context, .. }) => {
            let args = context["recovery"]["suggested_retry_args"]
                .as_array()
                .ok_or("retry args")?;
            let retry_tail = args.len().checked_sub(2).ok_or("retry tail")?;
            assert_eq!(args[retry_tail].as_str(), Some("--expect-hash"));
            assert_eq!(args[retry_tail + 1].as_str(), Some(hash.as_str()));
            let retry = context["recovery"]["suggested_retry"]
                .as_str()
                .unwrap_or_default();
            assert!(
                retry.ends_with(&format!(" --expect-hash {hash}")),
                "{retry}"
            );
            Ok(())
        }
        other => Err(format!("expected a terminal close refusal, got {other:?}").into()),
    }
}

/// A terminal retry fills only missing fields and keeps the original revision guard.
#[test]
fn terminal_retry_preserves_evidence_and_existing_fields() -> Result<(), Box<dyn std::error::Error>>
{
    let (_directory, pm_root) = root("{}")?;
    create_item(&pm_root, request())?;
    let mut closing = closure_request();
    closing.fields.resolution = Some("Stored".to_owned());
    let closed = close_item(&pm_root, &pm_root, closing)?;
    let mut retry = closure_request();
    retry.fields.resolution = Some("Ignore".to_owned());
    retry.fields.expected_result = Some(" --literal ".to_owned());
    retry.fields.actual_result = Some("  ".to_owned());
    let Err(PmRustError::CommandRefusal { context, .. }) = close_item(&pm_root, &pm_root, retry)
    else {
        return Err("expected terminal refusal".into());
    };
    let args = vec![
        "--pm-path".to_owned(),
        pm_root.to_string_lossy().into_owned(),
        "update".to_owned(),
        "sample-unit".to_owned(),
        "--expected-result=--literal".to_owned(),
        "--actual-result".to_owned(),
        "<value>".to_owned(),
        "--expect-hash".to_owned(),
        closed.after_hash,
    ];
    assert_eq!(
        context["recovery"]["suggested_retry_args"],
        serde_json::json!(args)
    );
    assert_eq!(
        context["recovery"]["suggested_retry"],
        crate::render_pm_command(&args)
    );
    Ok(())
}

/// Closure retains the completion fact when its exact tracker command is withheld.
#[cfg(any(unix, windows))]
#[test]
fn close_completion_omits_unrepresentable_tracker_advice() -> Result<(), Box<dyn std::error::Error>>
{
    use std::ffi::OsString;

    for name in [
        OsString::from("line\nbreak"),
        crate::test_native_path::non_utf8_component(),
    ] {
        let (_directory, pm_root) = root("{}")?;
        let display = pm_root.join(name);
        create_item(&pm_root, request())?;
        let mut strict = closure_request();
        strict.fields.validate_close = Some("strict".to_owned());
        let Err(PmRustError::CommandRefusal { context, .. }) =
            close_item(&pm_root, &display, strict)
        else {
            return Err("expected missing close evidence".into());
        };
        assert_eq!(context["code"], "close_validation_missing_fields");
        assert_eq!(context["recovery"]["missing"][0], "--resolution");
        if display.to_str().is_none() {
            assert!(context["recovery"].get("next_best_command").is_none());
            assert!(context["recovery"].get("next_best_command_args").is_none());
        }
        let result = close_item(&pm_root, &display, closure_request())?;
        let receipt = result.close_receipt.ok_or("close receipt")?;
        assert_eq!(receipt["status"], "closed");
        assert_eq!(receipt["completion"]["source"], "close_time");
        assert_eq!(receipt["completion"]["timestamp"], TS);
        assert!(receipt["completion"].get("hint").is_none());
    }
    Ok(())
}

/// Legacy assigned items report their assignee as holder when no claim principal was stored.
#[test]
fn close_reports_legacy_assignee_as_released_holder() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    create_item(&pm_root, request())?;
    let (_, mut item) = locate_item(&pm_root, "sample-unit")?;
    item.metadata
        .extra
        .insert("assignee".to_owned(), "legacy-holder".into());
    assert!(!item.metadata.extra.contains_key("claim_principal"));
    assert_eq!(
        released_claim_by_other(&item, "unit-agent"),
        Some(serde_json::json!({
            "previous_assignee":"legacy-holder", "previous_principal":"legacy-holder"
        }))
    );
    assert!(released_claim_by_other(&item, "legacy-holder").is_none());
    Ok(())
}

/// Closure ownership and predecessor cleanup preserve strict and advisory governance.
#[test]
fn closure_ownership_and_predecessor_storage() -> Result<(), Box<dyn std::error::Error>> {
    for policy in ["none", "warn", "strict"] {
        for force in [false, true] {
            let settings = serde_json::json!({"governance":{"preset":"custom","ownership_enforcement":policy,"require_close_reason":true},"item_format":"toon"});
            let (_directory, pm_root) = root(&settings.to_string())?;
            create_item(&pm_root, request())?;
            let owner = OwnershipItem {
                id: "sample-unit".to_owned(),
                author: "other-owner".to_owned(),
                timestamp: Some(TS.to_owned()),
                message: None,
                force: false,
                if_available: false,
                provenance_role: None,
            };
            ownership_item_with_options(
                &pm_root,
                &owner,
                crate::ownership::OwnershipAction::Claim,
                &crate::OwnershipOptions::default(),
                &mut || Ok(()),
                &mut |_, _| {},
            )?;
            let mut closing = closure_request();
            closing.fields.force = force;
            let result = close_item(&pm_root, &pm_root, closing);
            if policy == "strict" && !force {
                assert!(matches!(result, Err(PmRustError::OwnershipRefusal { .. })));
            } else {
                let receipt = result?.close_receipt.ok_or("receipt")?;
                assert_eq!(receipt["status"], "closed");
                assert_eq!(
                    receipt["released_claim"],
                    serde_json::json!({
                        "previous_assignee": "other-owner",
                        "previous_principal": "other-owner"
                    })
                );
                let warnings = receipt["warnings"].as_array().ok_or("warnings")?;
                assert!(warnings.iter().any(|warning| {
                    warning.as_str() == Some("claim_released:sample-unit:other-owner")
                }));
                if policy == "warn" && !force {
                    assert!(
                        warnings[0]
                            .as_str()
                            .is_some_and(|warning| { warning.starts_with("ownership_warning") })
                    );
                }
            }
        }
    }
    let (_directory, pm_root) = root("{}")?;
    let created = create_item(&pm_root, request())?;
    let path = pm_root.join(&created.item_path);
    let mut document = created.item;
    document
        .metadata
        .extra
        .insert("blocked_by".to_owned(), serde_json::json!("sample-prior"));
    document
        .metadata
        .extra
        .insert("blocked_reason".to_owned(), serde_json::json!("Waiting"));
    document.metadata.extra.insert("dependencies".to_owned(),serde_json::json!([{"kind":"blocked_by","id":"sample-prior"},{"kind":"blocked_by","id":"sample-other"},{"kind":"related","id":"sample-linked"},{"kind":"blocked_by"}]));
    fs::write(path, canonical_item_bytes(&document)?)?;
    let result = close_item(&pm_root, &pm_root, closure_request())?;
    assert!(!result.item.metadata.extra.contains_key("blocked_by"));
    assert!(!result.item.metadata.extra.contains_key("blocked_reason"));
    assert_eq!(
        result.item.metadata.extra["dependencies"],
        document.metadata.extra["dependencies"]
    );
    assert_eq!(
        result.close_receipt.ok_or("receipt")?["warnings"],
        serde_json::json!(["closed_preserved_predecessors:sample-unit:sample-prior,sample-other"])
    );
    Ok(())
}

/// Duplicate traversal refuses chains and malformed target documents without writes.
#[test]
fn closure_duplicate_chain_boundaries() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    create_item(&pm_root, request())?;
    assert!(matches!(
        duplicate_target(&pm_root, "sample-unit", Some("sample-unit")),
        Err(PmRustError::CommandRefusal { context, .. }) if context["code"] == "duplicate_target_self"
    ));
    let mut target = request();
    target.id = "sample-target".to_owned();
    let created = create_item(&pm_root, target)?;
    let path = pm_root.join(created.item_path);
    for duplicate in ["sample-unit", "sample-absent", "sample-target"] {
        let mut document = created.item.clone();
        document
            .metadata
            .extra
            .insert("duplicate_of".to_owned(), serde_json::json!(duplicate));
        fs::write(&path, canonical_item_bytes(&document)?)?;
        assert!(duplicate_target(&pm_root, "sample-unit", Some("sample-target")).is_err());
    }
    fs::write(&path, "invalid document")?;
    assert!(duplicate_target(&pm_root, "sample-unit", Some("sample-target")).is_err());
    fs::write(&path, canonical_item_bytes(&created.item)?)?;
    assert_eq!(duplicate_target(&pm_root, "sample-unit", Some(" "))?, None);
    assert_eq!(
        duplicate_target(&pm_root, "sample-unit", Some(" sample-target "))?,
        Some("sample-target".to_owned())
    );
    Ok(())
}

/// Legacy serialized close requests default new controls and permit resolution reasons.
#[test]
fn closure_request_deserialization_defaults() -> Result<(), Box<dyn std::error::Error>> {
    let closing: CloseItem = serde_json::from_value(
        serde_json::json!({"id":"sample-unit","author":"unit-agent","resolution":"Fixed"}),
    )?;
    assert!(closing.reason.is_empty());
    assert!(!closing.fields.force);
    assert_eq!(closing.fields.resolution.as_deref(), Some("Fixed"));
    Ok(())
}

/// Full inline closure options are exercised through the SDK on canonical storage.
#[test]
fn closure_sdk_fields_and_evidence_modes() -> Result<(), Box<dyn std::error::Error>> {
    for mode in ["off", "warn", "strict"] {
        let (_directory, pm_root) = root("{}")?;
        create_item(&pm_root, request())?;
        let mut closing = closure_request();
        closing.fields = CloseFields {
            resolution: Some(" Fixed ".to_owned()),
            expected_result: Some("Expected".to_owned()),
            actual_result: Some("Actual".to_owned()),
            completed_at: Some("2026-08-03".to_owned()),
            message: Some("Evidence".to_owned()),
            validate_close: Some(mode.to_owned()),
            ..CloseFields::default()
        };
        let result = close_item(&pm_root, &pm_root, closing)?;
        assert_eq!(result.item.metadata.extra["resolution"], "Fixed");
        assert_eq!(
            result.item.metadata.extra["completed_at"],
            "2026-08-03T00:00:00.000Z"
        );
        assert!(serde_json::to_value(&result)?["item_path"].is_string());
        let receipt = result.close_receipt.ok_or("receipt")?;
        assert_eq!(receipt["status"], "closed");
        assert!(receipt.get("follow_up").is_none());
        assert!(receipt.get("recovery").is_none());
    }
    for mode in ["warn", "strict"] {
        let (_directory, pm_root) = root("{}")?;
        create_item(&pm_root, request())?;
        let mut closing = closure_request();
        closing.fields.validate_close = Some(mode.to_owned());
        let result = close_item(&pm_root, &pm_root, closing);
        if mode == "strict" {
            assert!(matches!(
                result,
                Err(PmRustError::CommandRefusal { exit_code: 2, .. })
            ));
        } else {
            // Successful warn closes return the completion follow-up instead of
            // failure recovery (GH-1464).
            let receipt = result?.close_receipt.ok_or("receipt")?;
            assert_eq!(receipt["status"], "closed");
            assert!(receipt.get("recovery").is_none());
            assert_eq!(
                receipt["follow_up"],
                serde_json::json!({
                    "kind": "complete_close_evidence",
                    "missing": ["--resolution", "--expected-result", "--actual-result"],
                    "suggested_command": format!(
                        "pm --pm-path {} update sample-unit --resolution \"<value>\" --expected-result \"<value>\" --actual-result \"<value>\"",
                        crate::quote_command_arg(&pm_root.to_string_lossy())
                    ),
                    "suggested_command_args": [
                        "--pm-path", pm_root.to_string_lossy().as_ref(),
                        "update", "sample-unit", "--resolution", "<value>",
                        "--expected-result", "<value>", "--actual-result", "<value>"
                    ]
                })
            );
        }
    }
    let (_directory, pm_root) = root(r#"{"governance":{"require_close_reason":false}}"#)?;
    create_item(&pm_root, request())?;
    let mut closing = closure_request();
    closing.reason.clear();
    assert!(
        !close_item(&pm_root, &pm_root, closing)?
            .item
            .metadata
            .extra
            .contains_key("close_reason")
    );
    for mode in [
        Some(""),
        Some("none"),
        Some("disabled"),
        Some("invalid"),
        None,
    ] {
        let result = close_mode(mode, &serde_json::json!({}));
        assert_eq!(result.is_err(), mode == Some("invalid"));
    }
    for value in [
        "+9223372036854775807m",
        "-9223372036854775807m",
        "not-a-date",
        "+3d+1h",
    ] {
        assert!(close_completion(value, TS).is_err());
    }
    for value in [
        "xxxx-02-01",
        "2026-xx-01",
        "2026-01-xx",
        "x",
        "abcdefgh",
        "20260820",
    ] {
        let _ = close_calendar(value)?;
    }
    Ok(())
}

/// Duplicate fallback, child validation and preexisting completion evidence remain durable.
#[test]
fn closure_sdk_duplicate_children_and_completion() -> Result<(), Box<dyn std::error::Error>> {
    for mode in ["off", "warn", "strict"] {
        let (_directory, pm_root) = root("{}")?;
        create_item(&pm_root, request())?;
        let mut child = request();
        child.id = "sample-child".to_owned();
        let child = create_item(&pm_root, child)?;
        let mut document = child.item;
        document.metadata.parent = Some("sample-unit".to_owned());
        fs::write(
            pm_root.join(child.item_path),
            canonical_item_bytes(&document)?,
        )?;
        let mut closing = closure_request();
        closing.fields = CloseFields {
            resolution: Some("Fixed".to_owned()),
            expected_result: Some("Expected".to_owned()),
            actual_result: Some("Actual".to_owned()),
            validate_close: Some(mode.to_owned()),
            ..CloseFields::default()
        };
        let result = close_item(&pm_root, &pm_root, closing);
        if mode == "strict" {
            assert!(matches!(
                result,
                Err(PmRustError::CommandRefusal { exit_code: 2, .. })
            ));
        } else {
            assert!(
                result?.close_receipt.ok_or("receipt")?["warnings"][0]
                    .as_str()
                    .is_some_and(|warning| warning.contains("children"))
            );
        }
    }
    let (_directory, pm_root) = root("{}")?;
    create_item(&pm_root, request())?;
    let mut target = request();
    target.id = "sample-target".to_owned();
    let target = create_item(&pm_root, target)?;
    let mut closing = closure_request();
    closing.fields.duplicate_of = Some("sample-target".to_owned());
    closing.fields.validate_close = Some("strict".to_owned());
    closing.fields.resolution = Some("Supplied resolution".to_owned());
    let result = close_item(&pm_root, &pm_root, closing)?;
    assert_eq!(result.item.metadata.extra["duplicate_of"], "sample-target");
    assert_eq!(
        result.item.metadata.extra["resolution"],
        "Supplied resolution"
    );
    let mut repeated = closure_request();
    repeated.fields.force = true;
    assert_eq!(
        close_item(&pm_root, &pm_root, repeated)?
            .item
            .metadata
            .extra["completed_at"],
        result.item.metadata.extra["completed_at"]
    );
    let mut target_doc = target.item;
    target_doc.metadata.extra.insert(
        "duplicate_of".to_owned(),
        serde_json::json!("sample-corrupt"),
    );
    fs::write(
        pm_root.join(target.item_path),
        canonical_item_bytes(&target_doc)?,
    )?;
    fs::write(pm_root.join("tasks/sample-corrupt.toon"), "invalid")?;
    assert!(matches!(
        duplicate_target(&pm_root, "sample-unit", Some("sample-target")),
        Err(PmRustError::InvalidItemDocument { .. })
    ));
    Ok(())
}

/// SDK refusal propagation leaves item and history bytes unchanged.
#[test]
fn closure_sdk_refusals_preserve_before_images() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    let created = create_item(&pm_root, request())?;
    let before = fs::read(pm_root.join(&created.item_path))?;
    let history = fs::read(pm_root.join(&created.history_path))?;
    for fields in [
        CloseFields {
            duplicate_of: Some("sample-absent".to_owned()),
            ..CloseFields::default()
        },
        CloseFields {
            validate_close: Some("invalid".to_owned()),
            ..CloseFields::default()
        },
        CloseFields {
            completed_at: Some("2026-02-30".to_owned()),
            ..CloseFields::default()
        },
    ] {
        let mut request = closure_request();
        request.fields = fields;
        assert!(matches!(
            close_item(&pm_root, &pm_root, request),
            Err(PmRustError::CommandRefusal { exit_code: 2, .. })
        ));
        assert_eq!(fs::read(pm_root.join(&created.item_path))?, before);
        assert_eq!(fs::read(pm_root.join(&created.history_path))?, history);
    }
    ownership_item(
        &pm_root,
        &OwnershipItem {
            id: "sample-unit".to_owned(),
            author: "unit-agent".to_owned(),
            timestamp: Some(TS.to_owned()),
            message: None,
            force: false,
            if_available: false,
            provenance_role: None,
        },
        true,
    )?;
    let closed = close_item(&pm_root, &pm_root, closure_request())?;
    assert_eq!(closed.item.metadata.status, "closed");
    assert!(!closed.item.metadata.extra.contains_key("assignee"));
    assert!(
        closed
            .close_receipt
            .ok_or("receipt")?
            .get("warnings")
            .is_none()
    );
    Ok(())
}

/// An unreadable closure recovery journal leaves the before-image and history unchanged.
#[test]
fn closure_recovery_failure_preserves_before_image() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    let created = create_item(&pm_root, request())?;
    let before = fs::read(pm_root.join(&created.item_path))?;
    let history = fs::read(pm_root.join(&created.history_path))?;
    fs::create_dir(pm_root.join("runtime/transactions/close-sample-unit.json"))?;
    assert!(close_item(&pm_root, &pm_root, closure_request()).is_err());
    assert_eq!(fs::read(pm_root.join(created.item_path))?, before);
    assert_eq!(fs::read(pm_root.join(created.history_path))?, history);
    Ok(())
}

/// Failed history publication retains the closure journal for an idempotent retry.
#[test]
fn closure_history_failure_retains_recoverable_commit() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    let created = create_item(&pm_root, request())?;
    let history_path = pm_root.join(&created.history_path);
    let history_backup = pm_root.join("history-backup.jsonl");
    let before_history = fs::read_to_string(&history_path)?;
    fs::rename(&history_path, &history_backup)?;
    fs::create_dir(&history_path)?;
    assert!(matches!(
        close_item(&pm_root, &pm_root, closure_request()),
        Err(PmRustError::Io { .. })
    ));
    let committed = fs::read_to_string(pm_root.join(&created.item_path))?;
    assert_eq!(
        locate_item(&pm_root, "sample-unit")?.1.metadata.status,
        "closed"
    );
    let journal = pm_root.join("runtime/transactions/close-sample-unit.json");
    assert!(journal.is_file());
    fs::remove_dir(&history_path)?;
    fs::rename(&history_backup, &history_path)?;
    recover_mutation(&pm_root, "close", "sample-unit")?;
    assert!(!journal.exists());
    assert_eq!(
        fs::read_to_string(pm_root.join(created.item_path))?,
        committed
    );
    let recovered = fs::read_to_string(&history_path)?;
    assert!(recovered.starts_with(&before_history));
    assert_eq!(recovered.lines().count(), 2);
    assert_eq!(
        serde_json::from_str::<Value>(recovered.lines().last().ok_or("close history")?)?["op"],
        "close"
    );
    recover_mutation(&pm_root, "close", "sample-unit")?;
    assert_eq!(fs::read_to_string(history_path)?, recovered);
    Ok(())
}

/// Identifier grammar is enforced before even creating a locks directory.
#[test]
fn closure_prelock_identifier_grammar() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    for id in ["", "-leading", "trailing-", "bad/id", "bad id"] {
        assert!(matches!(
            acquire_lock(&pm_root, id, "unit-agent", &locks(1_800), false, 0,),
            Err(PmRustError::InvalidMutationRequest { .. })
        ));
        assert!(!pm_root.join("locks").exists());
    }
    Ok(())
}

/// Complete terminal evidence needs no recovery, while stored children sort deterministically.
#[test]
fn closure_complete_terminal_and_multiple_children() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    create_item(&pm_root, request())?;
    let mut closing = closure_request();
    closing.force_stale_lock = true;
    closing.fields = CloseFields {
        resolution: Some("Fixed".to_owned()),
        expected_result: Some("Expected".to_owned()),
        actual_result: Some("Actual".to_owned()),
        ..CloseFields::default()
    };
    close_item(&pm_root, &pm_root, closing)?;
    assert!(
        matches!(close_item(&pm_root,&pm_root,closure_request()),Err(PmRustError::CommandRefusal{context,..}) if context.get("recovery").is_none())
    );
    let (_other, root) = root("{}")?;
    create_item(&root, request())?;
    for id in ["sample-z", "sample-a"] {
        let mut child = request();
        child.id = id.to_owned();
        let child = create_item(&root, child)?;
        let mut document = child.item;
        document.metadata.parent = Some("sample-unit".to_owned());
        fs::write(root.join(child.item_path), canonical_item_bytes(&document)?)?;
    }
    assert_eq!(
        close_item(&root, &root, closure_request())?
            .close_receipt
            .ok_or("receipt")?["warnings"],
        serde_json::json!(["closed_with_active_children:sample-unit:sample-a,sample-z"])
    );
    Ok(())
}

/// Runtime-schema and corrupt-corpus failures refuse before canonical close publication.
#[test]
fn closure_read_failures_preserve_item_bytes() -> Result<(), Box<dyn std::error::Error>> {
    for corrupt_schema in [true, false] {
        let (_directory, pm_root) = root("{}")?;
        let created = create_item(&pm_root, request())?;
        let path = pm_root.join(&created.item_path);
        let before = fs::read(&path)?;
        if corrupt_schema {
            fs::write(
                pm_root.join("settings.json"),
                r#"{"schema":{"files":{"statuses":"missing-statuses.json"}}}"#,
            )?;
        } else {
            fs::write(pm_root.join("tasks/sample-corrupt.toon"), "invalid")?;
        }
        assert!(close_item(&pm_root, &pm_root, closure_request()).is_err());
        assert_eq!(fs::read(path)?, before);
    }
    Ok(())
}

/// A closure stays in the tracker it was given, also when another one lies below it.
#[test]
fn closure_uses_exactly_the_given_root() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().join("tracker");
    fs::create_dir(&root)?;
    fs::write(root.join("settings.json"), "{}")?;
    let inner = root.join(".agents/pm");
    fs::create_dir_all(&inner)?;
    fs::write(inner.join("settings.json"), "{}")?;
    let created = create_item(&root, request())?;
    let twin = create_item(&inner, request())?;
    let before = fs::read(inner.join(&twin.item_path))?;
    close_item(&root, &root, closure_request())?;
    assert!(fs::read_to_string(root.join(created.item_path))?.contains("status: closed"));
    assert_eq!(fs::read(inner.join(twin.item_path))?, before);
    Ok(())
}

/// Recovery hints must spell the caller-visible tracker path (Node's `path.resolve` form on Windows), never the canonical one.
#[test]
fn close_recovery_spells_the_display_root_not_the_canonical_root()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    create_item(&pm_root, request())?;
    let mut closing = closure_request();
    closing.fields.validate_close = Some("strict".to_owned());
    let display = std::path::Path::new("display-root/.agents/pm");
    match close_item(&pm_root, display, closing) {
        Err(PmRustError::CommandRefusal { context, .. }) => {
            let retry = context
                .get("recovery")
                .and_then(|recovery| recovery.get("suggested_retry"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            assert!(retry.contains("display-root/.agents/pm"), "{retry}");
            assert!(!retry.contains(&*pm_root.to_string_lossy()), "{retry}");
            Ok(())
        }
        other => Err(format!("expected a strict close refusal, got {other:?}").into()),
    }
}

/// Future collection fixture clocks cannot remove another writer's live lock.
#[test]
fn future_collection_preserves_held_lock() -> Result<(), Box<dyn std::error::Error>> {
    for (key, add) in [
        ("files", "src/a.rs"),
        ("docs", "README.md"),
        ("tests", "command=cargo test"),
    ] {
        let (directory, pm_root) = root(
            r#"{"governance":{"preset":"minimal"},"locks":{"ttl_seconds":1800,"wait_ms":0}}"#,
        )?;
        create_item(&pm_root, request())?;
        let workspace = crate::Workspace::discover(&pm_root)?;
        let held = acquire_lock(
            &pm_root,
            "sample-unit",
            "live-holder",
            &locks(1800),
            false,
            0,
        )?;
        let paths = [
            pm_root.join("tasks/sample-unit.toon"),
            pm_root.join("history/sample-unit.jsonl"),
            held.path.clone(),
        ];
        let before = paths.each_ref().map(|path| fs::read(path).ok());
        for force in [false, true] {
            let result = workspace.collection(
                "sample-unit",
                key,
                &crate::CollectionOptions {
                    author: "unit-agent".to_owned(),
                    timestamp: Some("9999-12-31T23:59:59.999Z".to_owned()),
                    add: vec![add.to_owned()],
                    force,
                    ..crate::CollectionOptions::default()
                },
                directory.path(),
            );
            assert_eq!(
                paths.each_ref().map(|path| fs::read(path).ok()),
                before,
                "held-lock bytes changed: {result:?}"
            );
            assert!(
                matches!(result, Err(PmRustError::OwnershipRefusal { context, .. }) if context["code"] == "lock_conflict")
            );
        }
        drop(held);
        assert!(!paths[2].exists());
    }
    Ok(())
}

/// Lease errors retain their exact path and underlying OS or filesystem diagnostic.
#[test]
fn gate_lease_errors_preserve_io_diagnostics() {
    let path = PathBuf::from("locks/sample-unit.lock.gate-lease");
    for source in [
        std::io::Error::from(ErrorKind::Unsupported),
        std::io::Error::from(ErrorKind::PermissionDenied),
        std::io::Error::from_raw_os_error(37),
    ] {
        let kind = source.kind();
        let os_code = source.raw_os_error();
        let message = source.to_string();
        let error = gate_lease_error(fs::TryLockError::Error(source), path.clone(), "sample-unit");
        let PmRustError::Io {
            path: actual,
            source,
        } = error
        else {
            assert!(
                matches!(error, PmRustError::Io { .. }),
                "a lease I/O failure was reported as contention: {error}"
            );
            return;
        };
        assert_eq!(actual, path);
        assert_eq!(source.kind(), kind);
        assert_eq!(source.raw_os_error(), os_code);
        assert_eq!(source.to_string(), message);
    }
    assert!(
        matches!(gate_lease_error(fs::TryLockError::WouldBlock, path, "sample-unit"),
        PmRustError::LockConflict { id } if id == "sample-unit")
    );
}

/// A contention diagnostic keeps its acquisition reason for any receipt contents, and
/// names the defect of a receipt that tells no owner.
#[test]
fn contention_diagnostic_does_not_reclassify_receipt_age() -> Result<(), Box<dyn std::error::Error>>
{
    let (_directory, pm_root) = root("{}")?;
    let request = OwnershipItem {
        id: "sample-unit".to_owned(),
        author: "unit-agent".to_owned(),
        timestamp: Some(TS.to_owned()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    fs::create_dir_all(pm_root.join("locks"))?;
    for (raw, defect) in [
        (None, None),
        (Some(""), Some("lock_info_invalid_json")),
        (Some(" \n\t"), Some("lock_info_invalid_json")),
        (Some("invalid"), Some("lock_info_invalid_json")),
        (Some("{}"), Some("lock_info_invalid_shape")),
        (
            Some(r#"{"created_at":"2000-01-01T00:00:00Z","owner":"holder"}"#),
            Some("lock_info_invalid_shape"),
        ),
        (
            Some(
                r#"{"id":"sample-unit","pid":1,"owner":"","ttl_seconds":1800,"created_at":"2000-01-01T00:00:00Z"}"#,
            ),
            None,
        ),
    ] {
        if let Some(raw) = raw {
            fs::write(pm_root.join("locks/sample-unit.lock"), raw)?;
        }
        let error = ownership_lock_refusal(&pm_root, &request.id, 0);
        let PmRustError::OwnershipRefusal {
            detail, context, ..
        } = error
        else {
            return Err(format!("unexpected lock refusal: {error}").into());
        };
        let known = defect.map_or_else(
            || "owner process unknown".to_owned(),
            |defect| format!("owner unknown: {defect}"),
        );
        assert_eq!(detail, format!("Item sample-unit is locked ({known})"));
        assert_eq!(context["code"], "lock_conflict");
        assert_eq!(context["reason"], defect.unwrap_or("lock_owner_unknown"));
        let required = context["required"].as_str().ok_or("required")?;
        assert_eq!(
            required.contains("When no pm command is running any more, remove "),
            defect.is_some()
        );
        assert_eq!(context["recovery"]["retry_after_ms"], 250);
    }
    Ok(())
}

/// A recent incomplete receipt is held until its initialization grace elapses.
#[test]
fn malformed_receipt_refuses_every_writer_without_force() -> Result<(), Box<dyn std::error::Error>>
{
    let (_directory, pm_root) = root("{}")?;
    fs::create_dir_all(pm_root.join("locks"))?;
    let path = pm_root.join("locks/sample-unit.lock");
    fs::write(&path, " ")?;
    assert!(matches!(
        acquire_lock_attempt(
            &pm_root,
            "sample-unit",
            "fixture",
            1_800,
            LockReclaim::Forced,
            TS
        ),
        Err(PmRustError::LockConflict { .. })
    ));
    fs::File::options()
        .write(true)
        .open(&path)?
        .set_modified(UNIX_EPOCH)?;
    let refused = acquire_lock_attempt(
        &pm_root,
        "sample-unit",
        "fixture",
        1_800,
        LockReclaim::Guarded,
        TS,
    )
    .err()
    .ok_or("expected malformed receipt refusal")?;
    assert!(matches!(
        refused,
        PmRustError::OwnershipRefusal { ref context, .. }
            if context["code"] == "stale_lock_requires_override"
    ));
    assert_eq!(fs::read_to_string(path)?, " ");
    Ok(())
}

/// Forced receipt-mode acquisition replaces expired leases and preserves fresh leases.
#[test]
fn forced_receipt_lock_acquisition_uses_timestamp_expiry() -> Result<(), Box<dyn std::error::Error>>
{
    let (_directory, pm_root) = root("{}")?;
    fs::create_dir_all(pm_root.join("locks"))?;
    let path = pm_root.join("locks/sample-unit.lock");
    let expired = serde_json::json!({
        "id":"sample-unit", "owner":"incumbent", "pid":process::id(),
        "created_at":"2000-01-01T00:00:00Z", "ttl_seconds":1800, "token":"old"
    });
    fs::write(&path, expired.to_string())?;
    let lock = acquire_lock_attempt(
        &pm_root,
        "sample-unit",
        "fixture",
        1_800,
        LockReclaim::Forced,
        TS,
    )?;
    let replaced: Value = serde_json::from_slice(&fs::read(&path)?)?;
    assert_eq!(replaced["created_at"], TS);
    assert_eq!(replaced["owner"], "fixture");
    drop(lock);

    let mut fresh = expired;
    fresh["created_at"] = serde_json::json!(TS);
    let raw = fresh.to_string();
    fs::write(&path, &raw)?;
    assert!(matches!(
        acquire_lock_attempt(
            &pm_root,
            "sample-unit",
            "fixture",
            1_800,
            LockReclaim::Forced,
            TS
        ),
        Err(PmRustError::LockConflict { .. })
    ));
    assert_eq!(fs::read_to_string(path)?, raw);
    Ok(())
}

/// Receipts without a readable age use file age under every governance mode.
#[test]
fn acquisition_uses_mtime_for_receipts_without_a_readable_age()
-> Result<(), Box<dyn std::error::Error>> {
    let nested = format!("{}0{}", "[".repeat(150), "]".repeat(150));
    for (preset, required, force) in [
        ("minimal", false, false),
        ("strict", true, false),
        ("strict", true, true),
    ] {
        let (_directory, pm_root) = root(&format!(
            r#"{{"governance":{{"preset":"{preset}","force_required_for_stale_lock":{required}}},"locks":{{"ttl_seconds":1800}}}}"#
        ))?;
        let settings = read_settings(&pm_root)?;
        let path = pm_root.join("locks/sample-unit.lock");
        fs::create_dir_all(pm_root.join("locks"))?;
        for (created, extension) in [
            ("2026-13-01T00:00:00Z", "null"),
            ("not a date 7x", "null"),
            ("Dec 23, 2026 05:00:00 GMT", "null"),
            (TS, "1e999"),
            (TS, nested.as_str()),
        ] {
            let raw = format!(
                r#"{{"id":"sample-unit","owner":"incumbent","pid":0,"created_at":"{created}","ttl_seconds":1800,"extension":{extension}}}"#
            );
            assert_eq!(
                serde_json::from_str::<Value>(&raw).is_ok(),
                extension == "null"
            );
            assert!(serde_json::from_str::<&serde_json::value::RawValue>(&raw).is_ok());
            for (mtime, expired) in [(SystemTime::now(), false), (UNIX_EPOCH, true)] {
                fs::write(&path, &raw)?;
                fs::File::options()
                    .write(true)
                    .open(&path)?
                    .set_modified(mtime)?;
                let result = acquire_lock(&pm_root, "sample-unit", "fixture", &settings, force, 0);
                if !expired {
                    assert!(
                        matches!(result, Err(PmRustError::LockConflict { .. })),
                        "fresh {created} / {extension} / {preset} / force={force}"
                    );
                } else if required && !force {
                    assert!(matches!(
                        result,
                        Err(PmRustError::OwnershipRefusal { context, .. })
                            if context["code"] == "stale_lock_requires_override"
                    ));
                } else {
                    let lock = result?;
                    let receipt: Value = serde_json::from_slice(&fs::read(&path)?)?;
                    assert_eq!(receipt["owner"], "fixture");
                    drop(lock);
                    assert!(!path.exists());
                    continue;
                }
                assert_eq!(fs::read_to_string(&path)?, raw);
            }
        }
    }
    Ok(())
}

/// A missing lock directory leaves the reclamation attempt retryable.
#[test]
fn acquisition_reports_missing_lock_directory_as_contention()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    let locks = pm_root.join("locks");
    let path = locks.join("sample-unit.lock");
    assert!(matches!(
        create_or_reclaim_lock(&pm_root, &path, "{}", "sample-unit", 1800, LockReclaim::Forced, TS),
        Err(PmRustError::LockConflict { id }) if id == "sample-unit"
    ));
    assert!(!locks.exists());
    Ok(())
}

/// A nonregular incumbent is an I/O fault after the exclusive create finds it.
#[cfg(any(unix, windows))]
#[test]
fn acquisition_propagates_incumbent_symlink_io_fault() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    fs::create_dir_all(pm_root.join("locks"))?;
    let path = pm_root.join("locks/sample-unit.lock");
    let target = pm_root.join("fixture");
    fs::write(&target, b"preserve the target")?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &path)?;
    #[cfg(windows)]
    if !windows_fs::symlink_created(std::os::windows::fs::symlink_file(&target, &path))? {
        return Ok(());
    }
    assert!(matches!(
        acquire_lock_attempt(&pm_root, "sample-unit", "fixture", 1800, LockReclaim::Forced, TS),
        Err(PmRustError::Io { path: failed, source })
            if failed == path && source.kind() == ErrorKind::InvalidInput
    ));
    #[cfg(unix)]
    assert_eq!(fs::read_link(&path)?, target);
    assert!(path.is_symlink());
    assert_eq!(fs::read(target)?, b"preserve the target");
    Ok(())
}

/// A failed recovery audit must retain the incumbent lock and all item bytes.
#[cfg(target_os = "linux")]
#[test]
fn dead_owner_recovery_requires_a_durable_intent() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    create_item(&pm_root, request())?;
    let item = pm_root.join("tasks/sample-unit.toon");
    let history = pm_root.join("history/sample-unit.jsonl");
    let before = (fs::read(&item)?, fs::read(&history)?);
    fs::create_dir_all(pm_root.join("locks"))?;
    let path = pm_root.join("locks/sample-unit.lock");
    let mut owner = crate::lock_owner::capture();
    owner["pid"] = serde_json::json!(process::id());
    owner["process_start_identity"] = serde_json::json!("0");
    owner["created_at"] = serde_json::json!(now_iso());
    owner["id"] = serde_json::json!("sample-unit");
    owner["owner"] = serde_json::json!("old-agent");
    owner["ttl_seconds"] = serde_json::json!(1800);
    owner["token"] = serde_json::json!("old-token");
    let raw = serde_json::to_string(&owner)?;
    fs::write(&path, &raw)?;
    fs::write(pm_root.join("locks/recoveries"), "blocked audit directory")?;
    assert!(matches!(
        acquire_lock(&pm_root, "sample-unit", "alpha", &locks(1_800), false, 0,),
        Err(PmRustError::Io { .. })
    ));
    assert_eq!(fs::read_to_string(&path)?, raw);
    fs::remove_file(pm_root.join("locks/recoveries"))?;
    RECOVERY_SYNC_HOOK.set(retain_recovery_directory);
    let refused = acquire_lock(&pm_root, "sample-unit", "alpha", &locks(1_800), false, 0);
    RECOVERY_SYNC_HOOK.set(keep_recovery_directory);
    assert!(
        matches!(refused, Err(PmRustError::Io { source, .. }) if source.kind() == ErrorKind::NotFound)
    );
    assert_eq!(fs::read_to_string(&path)?, raw);
    assert_eq!((fs::read(&item)?, fs::read(&history)?), before);
    assert_eq!(
        fs::read_dir(pm_root.join("locks/recoveries.retained"))?.count(),
        1
    );
    assert!(confirmed_dead_owner(&owner));
    let guard = acquire_lock(&pm_root, "sample-unit", "alpha", &locks(1_800), false, 0)?;
    let replacement: Value = serde_json::from_slice(&fs::read(&path)?)?;
    assert_eq!(replacement["owner"], "alpha");
    assert_ne!(replacement["token"], owner["token"]);
    let mut records = fs::read_dir(pm_root.join("locks/recoveries"))?;
    let audit = records.next().ok_or("missing recovery audit")??;
    assert!(records.next().is_none());
    let audit: Value = serde_json::from_slice(&fs::read(audit.path())?)?;
    assert_eq!(audit["event"], "owner_dead_recovery_attempt");
    assert_eq!(audit["lock"], owner);
    drop(guard);
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
/// Recovery intent flushes both the receipt entry and its newly created directory entry.
fn recovery_intent_flushes_receipt_and_new_directory() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir()?;
    let locks = directory.path().join("locks");
    fs::create_dir(&locks)?;
    let path = locks.join("sample-owner.lock");
    let owner = serde_json::json!({"owner":"original-agent"});
    let raw = serde_json::to_string(&owner)?;
    fs::write(&path, &raw)?;
    for expected_count in [1, 2] {
        SYNCED_PARENTS.with_borrow_mut(Vec::clear);
        record_dead_owner(&path, &owner)?;
        let synced = SYNCED_PARENTS.with_borrow_mut(std::mem::take);
        assert_eq!(synced, [locks.join("recoveries"), locks.clone()]);
        assert_eq!(fs::read_to_string(&path)?, raw);
        let receipts = fs::read_dir(locks.join("recoveries"))?.collect::<Result<Vec<_>, _>>()?;
        assert_eq!(receipts.len(), expected_count);
        for receipt in receipts {
            let value: Value = serde_json::from_slice(&fs::read(receipt.path())?)?;
            assert_eq!(value["event"], "owner_dead_recovery_attempt");
            assert_eq!(value["lock"], owner);
            assert_eq!(receipt.metadata()?.permissions().mode() & 0o777, 0o600);
        }
    }
    Ok(())
}

/// One real owner observation supplies both the text and structured refusal fields.
#[test]
fn ownership_refusal_observes_owner_once() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    let request = OwnershipItem {
        id: "sample-unit".to_owned(),
        author: "unit-agent".to_owned(),
        timestamp: Some(TS.to_owned()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    fs::create_dir_all(pm_root.join("locks"))?;
    for start in [None, Some("0"), Some("invalid")] {
        let mut owner = crate::lock_owner::capture();
        owner["pid"] = serde_json::json!(process::id());
        owner["id"] = serde_json::json!("sample-unit");
        owner["owner"] = serde_json::json!("holder");
        owner["created_at"] = serde_json::json!(TS);
        owner["ttl_seconds"] = serde_json::json!(1800);
        if let Some(start) = start {
            owner["process_start_identity"] = serde_json::json!(start);
        }
        let expected = crate::lock_owner::inspect(&owner);
        fs::write(
            pm_root.join("locks/sample-unit.lock"),
            serde_json::to_vec(&owner)?,
        )?;
        let before = crate::lock_owner::INSPECT_CALLS.get();
        let error = ownership_lock_refusal(&pm_root, &request.id, 25);
        assert_eq!(crate::lock_owner::INSPECT_CALLS.get() - before, 1);
        let PmRustError::OwnershipRefusal { detail, context } = error else {
            return Err(format!("unexpected refusal: {error}").into());
        };
        assert_eq!(
            detail,
            format!(
                "Item sample-unit is locked (owner holder) (owner process {expected}) after waiting 25ms"
            )
        );
        assert_eq!(context["reason"], format!("lock_owner_{expected}"));
    }
    Ok(())
}

/// Invalid wait overrides retain configured admission; valid milliseconds take precedence.
#[test]
fn environment_lock_wait_budget_is_bounded() {
    for (raw, expected) in [
        (None, 12),
        (Some(""), 12),
        (Some("x"), 12),
        (Some("-1"), 12),
        (Some("0"), 0),
        (Some(" 250 "), 250),
        (Some("9007199254740992"), 12),
        (Some("999999999999999999999999"), 12),
    ] {
        assert_eq!(lock_wait_budget(raw, 12), expected);
    }
}

/// Invalid receipt shape, blank ownership token and invalid clocks cannot permit early recovery.
#[cfg(target_os = "linux")]
#[test]
fn malformed_dead_owner_receipts_are_not_reclaimed() {
    let mut value = crate::lock_owner::capture();
    value["id"] = serde_json::json!("sample-one");
    value["owner"] = serde_json::json!("alpha");
    value["pid"] = serde_json::json!(process::id());
    value["process_start_identity"] = serde_json::json!("0");
    value["created_at"] = serde_json::json!(now_iso());
    value["ttl_seconds"] = serde_json::json!(1800);
    assert!(
        confirmed_dead_owner(&value),
        "legacy tokenless receipts remain valid"
    );
    value["token"] = serde_json::json!("token");
    assert!(confirmed_dead_owner(&value));
    for field in ["id", "pid", "owner", "ttl_seconds", "created_at", "token"] {
        let mut invalid = value.clone();
        invalid[field] = Value::Null;
        assert!(
            !confirmed_dead_owner(&invalid),
            "invalid {field} authorized recovery"
        );
    }
    for (field, invalid) in [("token", ""), ("token", "  "), ("created_at", "invalid")] {
        let mut candidate = value.clone();
        candidate[field] = serde_json::json!(invalid);
        assert!(!confirmed_dead_owner(&candidate));
    }
    value["process_start_identity"] = serde_json::json!("invalid");
    assert!(!confirmed_dead_owner(&value));
}

/// A released incumbent is retryable whether it vanishes before reread or before unlink.
#[test]
fn stale_owner_disappearance_is_contention_not_a_write_failure()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("sample-vanished.lock");
    fs::write(&path, "observed owner")?;
    let incumbent = observe_incumbent(&path)?;
    fs::remove_file(&path)?;
    assert!(matches!(
        remove_incumbent(&path, "sample-vanished", &incumbent),
        Err(PmRustError::LockConflict { .. })
    ));
    for kind in [ErrorKind::NotFound, ErrorKind::PermissionDenied] {
        assert!(matches!(
            finish_lock_removal(&path, "sample-vanished", Err(std::io::Error::from(kind))),
            Err(PmRustError::LockConflict { .. })
        ));
    }
    assert!(matches!(
        finish_lock_removal(
            &path,
            "sample-vanished",
            Err(std::io::Error::from(ErrorKind::InvalidInput))
        ),
        Err(PmRustError::Io { .. })
    ));
    fs::create_dir(&path)?;
    assert!(matches!(
        remove_incumbent(&path, "sample-vanished", &incumbent),
        Err(PmRustError::Io { path: failed, .. }) if failed == path
    ));
    Ok(())
}

/// A resolved zero-wait override wins over the original tracker budget.
#[test]
fn resolved_zero_wait_budget_is_used_without_rereading_settings()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&mutation_settings(2_000))?;
    create_item(&pm_root, request())?;
    let configured_settings = read_settings(&pm_root)?;
    assert_eq!(configured_settings.locks.wait_ms, 2_000);
    let held = acquire_lock(
        &pm_root,
        "sample-unit",
        "holder",
        &configured_settings,
        false,
        0,
    )?;
    ITEM_LOCK_ATTEMPTS.set(0);
    let outcome = acquire_lock(
        &pm_root,
        "sample-unit",
        "contender",
        &configured_settings,
        false,
        0,
    );
    assert!(matches!(outcome, Err(PmRustError::LockConflict { .. })));
    assert_eq!(ITEM_LOCK_ATTEMPTS.get(), 1);
    drop(held);
    Ok(())
}

/// Identical legacy receipts cannot authorize deletion of a replacement inode.
#[test]
fn stale_lock_replacement_with_identical_bytes_is_preserved()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("sample-owner.lock");
    let raw = "legacy tokenless receipt";
    fs::write(&path, raw)?;
    let incumbent = observe_incumbent(&path)?;
    assert!(lock_identity_unchanged(&path, Some(&incumbent.identity)));
    let (observed_raw, observed_identity) = read_lock_owner(&path)?;
    assert_eq!(observed_raw, raw);
    assert!(same_gate_identity(&incumbent.identity, &observed_identity));
    assert!(!lock_identity_unchanged(&path, None));
    fs::rename(&path, directory.path().join("retired.lock"))?;
    fs::write(&path, raw)?;
    assert!(matches!(
        replace_incumbent(&path, "new lease", "sample-owner", &incumbent),
        Err(PmRustError::LockConflict { .. })
    ));
    assert_eq!(fs::read_to_string(&path)?, raw);
    let replacement = observe_incumbent(&path)?;
    remove_incumbent(&path, "sample-owner", &replacement)?;
    assert!(!path.exists());
    assert!(!lock_identity_unchanged(&path, Some(&incumbent.identity)));
    assert!(read_lock_owner(&path).is_err());
    fs::write(&path, [0xff])?;
    assert!(read_lock_owner(&path).is_err());
    Ok(())
}

/// A completed owner guard also preserves a same-byte replacement lock.
#[test]
fn released_lock_replacement_with_identical_bytes_is_preserved()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("sample-owner.lock");
    let held = create_lock_file(&path, "same receipt", "sample-owner")?;
    fs::rename(&path, directory.path().join("retired.lock"))?;
    fs::write(&path, "same receipt")?;
    drop(held);
    assert!(path.exists(), "released guard removed a replacement lock");
    assert_eq!(fs::read_to_string(&path)?, "same receipt");
    Ok(())
}

/// Failed lock initialization cleans up only the file that was opened by the writer.
#[test]
fn failed_lock_replacement_with_identical_bytes_is_preserved()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("sample-owner.lock");
    fs::write(&path, "same receipt")?;
    let read_only = File::open(&path)?;
    fs::rename(&path, directory.path().join("retired.lock"))?;
    fs::write(&path, "same receipt")?;
    assert!(matches!(
        write_lock_file(read_only, &path, "same receipt"),
        Err(PmRustError::Io { .. })
    ));
    assert!(path.exists(), "failed writer removed a replacement lock");
    assert_eq!(fs::read_to_string(&path)?, "same receipt");
    Ok(())
}

/// Create and update replay never apply documents whose IDs disagree with the target.
#[test]
fn admission_recovery_identity_revalidates_planned_and_current_images()
-> Result<(), Box<dyn std::error::Error>> {
    for operation in ["create", "update"] {
        for state in ["missing", "before", "after"] {
            let (_directory, pm_root, before, history, mut journal) = completed_transaction()?;
            let item_path = pm_root.join("tasks/sample-unit.toon");
            let history_path = pm_root.join("history/sample-unit.jsonl");
            let mut wrong = decode_item(&item_path, &before)?;
            wrong.metadata.id = "sample-foreign".to_owned();
            let wrong_bytes = canonical_item_bytes(&wrong)?;
            journal.item_bytes.clone_from(&wrong_bytes);
            journal.before_item_hash = history::document_hash(&OrderedDocument::from_document(
                &decode_item(&item_path, &before)?,
            ));
            let journal_path =
                pm_root.join(format!("runtime/transactions/{operation}-sample-unit.json"));
            fs::write(&journal_path, serde_json::to_vec(&journal)?)?;
            match state {
                "missing" => fs::remove_file(&item_path)?,
                "after" => fs::write(&item_path, &wrong_bytes)?,
                _ => {}
            }
            let observed = fs::read(&item_path).ok();
            let saved_journal = fs::read(&journal_path)?;
            let result = if operation == "create" {
                recover(&pm_root, "sample-unit")
            } else {
                recover_mutation(&pm_root, "update", "sample-unit").map(|_| ())
            };
            assert!(
                matches!(result, Err(PmRustError::RecoveryConflict { .. })),
                "{operation}/{state}"
            );
            assert_eq!(fs::read(&item_path).ok(), observed);
            assert_eq!(fs::read(&history_path)?, history.as_bytes());
            assert_eq!(fs::read(&journal_path)?, saved_journal);
        }
    }
    // A valid planned image cannot authorize replay over an unresolvable before-image.
    let (_directory, pm_root, before, history, mut journal) = completed_transaction()?;
    let path = pm_root.join("tasks/sample-unit.toon");
    let mut foreign = decode_item(&path, &before)?;
    foreign.metadata.id = "sample-foreign".into();
    journal.before_item_hash = history::document_hash(&OrderedDocument::from_document(&foreign));
    let foreign_bytes = canonical_item_bytes(&foreign)?;
    fs::write(&path, &foreign_bytes)?;
    let pending = pm_root.join("runtime/transactions/update-sample-unit.json");
    fs::write(&pending, serde_json::to_vec(&journal)?)?;
    assert!(matches!(
        recover_mutation(&pm_root, "update", "sample-unit"),
        Err(PmRustError::RecoveryConflict { .. })
    ));
    assert_eq!(fs::read(&path)?, foreign_bytes.as_bytes());
    assert_eq!(
        fs::read(pm_root.join("history/sample-unit.jsonl"))?,
        history.as_bytes()
    );
    // Malformed plans also fail before writing a missing target.
    journal.item_bytes = "not an item".into();
    fs::write(&pending, serde_json::to_vec(&journal)?)?;
    fs::remove_file(&path)?;
    assert!(matches!(
        recover_mutation(&pm_root, "update", "sample-unit"),
        Err(PmRustError::RecoveryConflict { .. })
    ));
    assert!(!path.exists());
    Ok(())
}

/// Legacy rows with no operation cannot establish when a claim began.
#[test]
fn round5_legacy_assignment_evidence_without_operation() -> Result<(), Box<dyn std::error::Error>> {
    let (_temp, root) = root("{}")?;
    let document = create_item(&root, request())?.item;
    let path = root.join("history/legacy.jsonl");
    fs::write(
        &path,
        serde_json::to_string(&serde_json::json!({
            "ts":TS,"patch":[{"path":"/metadata/assignee","value":"alpha"}]
        }))?,
    )?;
    for holder in ["alpha", "beta"] {
        let evidence = claim_activity::evidence(&path, &document, holder, TS, 72);
        assert_eq!(evidence["claimed_by"], holder);
        assert_eq!(evidence["claimed_at"], Value::Null);
        assert_eq!(evidence["claim_source"], "unknown");
        assert_eq!(evidence["claim_activity"]["history_unreadable"], true);
        assert_eq!(
            evidence["claim_activity"]["stale_policy"]["eligible_at"],
            Value::Null
        );
    }
    Ok(())
}

/// Claim admission refuses an unreadable runtime registry, while release retains its allowed bypass.
#[test]
fn round5_claim_registry_read_failure_keeps_release_available()
-> Result<(), Box<dyn std::error::Error>> {
    let (_temp, root) = root(&settings("sample-", "toon", 1800))?;
    create_item(&root, request())?;
    let owner = OwnershipItem {
        id: "sample-unit".to_owned(),
        author: "unit-agent".to_owned(),
        timestamp: Some(TS.to_owned()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    ownership_item(&root, &owner, true)?;
    let item = root.join("tasks/sample-unit.toon");
    let history = root.join("history/sample-unit.jsonl");
    let before = (fs::read(&item)?, fs::read(&history)?);
    fs::create_dir_all(root.join("schema/statuses.json"))?;
    assert!(matches!(
        ownership_item(&root, &owner, true),
        Err(PmRustError::Io { .. })
    ));
    assert_eq!((fs::read(&item)?, fs::read(&history)?), before);
    assert_eq!(ownership_item(&root, &owner, false)?.changed_field_count, 2);
    fs::remove_dir(root.join("schema/statuses.json"))?;
    assert_eq!(ownership_item(&root, &owner, true)?.changed_field_count, 2);
    Ok(())
}

/// Missing and chained duplicate targets remain literal argv in recovery examples.
#[cfg(unix)]
#[test]
fn round15_duplicate_examples_shell_round_trip() -> Result<(), Box<dyn std::error::Error>> {
    use crate::test_advice_corpus as corpus;
    let (_directory, root) = root("{}")?;
    create_item(&root, request())?;
    let path = root.join("tasks/sample-unit.toon");
    let baseline = decode_item(&path, &fs::read_to_string(&path)?)?;
    for value in &corpus::VALUES[..corpus::VALUES.len() - 1] {
        let target = format!("{value}-missing");
        let Err(PmRustError::CommandRefusal { context, .. }) =
            duplicate_target(&root, value, Some(target.as_str()))
        else {
            return Err("missing duplicate refusal".into());
        };
        if value.chars().any(char::is_control) {
            assert_eq!(context["examples"], serde_json::json!([]));
        } else {
            corpus::assert_shell_args(
                context["examples"][0].as_str().ok_or("example")?,
                &[
                    "pm",
                    "close",
                    value,
                    &format!("Duplicate of {target}"),
                    "--duplicate-of",
                    &target,
                ],
            )?;
        }
        let mut document = baseline.clone();
        document
            .metadata
            .extra
            .insert("duplicate_of".to_owned(), serde_json::json!(value));
        fs::write(&path, toon_format::encode_default(&document)?)?;
        let Err(PmRustError::CommandRefusal { context, .. }) =
            duplicate_target(&root, "sample-caller", Some("sample-unit"))
        else {
            return Err("chained duplicate refusal".into());
        };
        if value.chars().any(char::is_control) {
            assert_eq!(context["examples"], serde_json::json!([]));
        } else {
            corpus::assert_shell_args(
                context["examples"][0].as_str().ok_or("example")?,
                &[
                    "pm",
                    "close",
                    "sample-caller",
                    &format!("Duplicate of {value}"),
                    "--duplicate-of",
                    value,
                ],
            )?;
        }
    }
    Ok(())
}

/// A historical claim writes the requested history timestamp and holds a fresh lease.
#[test]
fn historical_claim_uses_a_live_lease() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) =
        root(r#"{"governance":{"preset":"strict"},"locks":{"wait_ms":0}}"#)?;
    create_item(&pm_root, request())?;
    let historical = "2000-01-01T00:00:00.000Z";
    let holder = OwnershipItem {
        id: "sample-unit".into(),
        author: "holder".into(),
        timestamp: Some(historical.into()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    let contender = OwnershipItem {
        author: "contender".into(),
        timestamp: None,
        ..holder.clone()
    };
    ownership_item_with_options(
        &pm_root,
        &holder,
        crate::ownership::OwnershipAction::Claim,
        &crate::OwnershipOptions::default(),
        &mut || {
            let raw = read_optional(&pm_root.join("locks/sample-unit.lock"))?
                .ok_or_else(|| invalid_mutation("missing live lease"))?;
            assert!(!ownership_lock_stale(&raw, &now_iso(), 1800));
            let result = ownership_item(&pm_root, &contender, true);
            assert!(matches!(
                result,
                Err(PmRustError::OwnershipRefusal { context, .. })
                    if context["code"] == "lock_conflict"
            ));
            Ok(())
        },
        &mut |_, _| {},
    )?;
    let history = fs::read_to_string(pm_root.join("history/sample-unit.jsonl"))?;
    let claim: Value = serde_json::from_str(history.lines().last().ok_or("claim history")?)?;
    assert_eq!(claim["ts"], historical);
    Ok(())
}

/// A skipped foreign claim projects a safe holder without altering legacy stored ownership.
#[test]
fn skipped_claim_redacts_legacy_result_without_writing() -> Result<(), Box<dyn std::error::Error>> {
    let (_temp, pm_root) = root(&settings("sample-", "toon", 1800))?;
    let mut document = create_item(&pm_root, request())?.item;
    let holder = "https://fixture:synthetic-secret@example.invalid";
    document
        .metadata
        .extra
        .insert("assignee".to_owned(), serde_json::json!(holder));
    document
        .metadata
        .extra
        .insert("claim_principal".to_owned(), serde_json::json!(holder));
    let path = pm_root.join("tasks/sample-unit.toon");
    let history = pm_root.join("history/sample-unit.jsonl");
    let bytes = canonical_item_bytes(&document)?;
    fs::write(&path, &bytes)?;
    let history_before = fs::read(&history)?;
    let workspace = crate::Workspace::discover(&pm_root)?;
    fs::write(
        pm_root.join("settings.json"),
        r#"{"governance":{"preset":"strict"}}"#,
    )?;
    let conflicting = OwnershipItem {
        id: "sample-unit".into(),
        author: "other".into(),
        timestamp: Some(TS.into()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    for error in [
        workspace.claim(&conflicting),
        workspace.release(&conflicting),
    ] {
        let Err(PmRustError::OwnershipRefusal { detail, context }) = error else {
            return Err("expected a foreign owner refusal".into());
        };
        assert!(detail.contains("https://[redacted]@example.invalid"));
        assert!(!format!("{detail} {context}").contains("synthetic-secret"));
        if context["code"] == "already_claimed_by" {
            assert_eq!(context["claimed_by"], "https://[redacted]@example.invalid");
        }
    }
    let result = ownership_item(
        &pm_root,
        &OwnershipItem {
            id: "sample-unit".to_owned(),
            author: "other".to_owned(),
            timestamp: Some(TS.to_owned()),
            message: None,
            force: false,
            if_available: true,
            provenance_role: None,
        },
        true,
    )?;
    assert_eq!(result.skipped, Some(true));
    assert_eq!(
        result.item.metadata.extra["assignee"],
        "https://[redacted]@example.invalid"
    );
    assert_eq!(
        result.item.metadata.extra["claim_principal"],
        "https://[redacted]@example.invalid"
    );
    assert_eq!(fs::read_to_string(&path)?, bytes);
    assert_eq!(fs::read(&history)?, history_before);
    Ok(())
}

/// Direct create and update reject private author values before lock or history writes.
#[test]
fn credential_authors_cannot_enter_native_mutations() -> Result<(), Box<dyn std::error::Error>> {
    let (temp, pm_root) = root(&settings("sample-", "toon", 1800))?;
    let author = "https://fixture:synthetic-secret@example.invalid".to_owned();
    let mut create = request();
    create.author.clone_from(&author);
    assert!(matches!(
        create_item(&pm_root, create),
        Err(PmRustError::IdentityCredentials {
            identity_source: "--author"
        })
    ));
    assert!(!pm_root.join("tasks/sample-unit.toon").exists());
    let outcome = create_item(&pm_root, request())?;
    let history = pm_root.join("history/sample-unit.jsonl");
    let item = pm_root.join("tasks/sample-unit.toon");
    let before = (fs::read(&item)?, fs::read(&history)?);
    assert!(matches!(
        update_item(
            &pm_root,
            serde_json::from_value(serde_json::json!({
                "id": outcome.item.metadata.id,
                "author": author,
                "title": "Changed"
            }))?,
        ),
        Err(PmRustError::IdentityCredentials {
            identity_source: "--author"
        })
    ));
    assert_eq!((fs::read(&item)?, fs::read(&history)?), before);

    let workspace = crate::Workspace::discover(&pm_root)?;
    let env = std::collections::BTreeMap::new();
    let clean = crate::AuthorIdentity::resolve(Some("fixture"), None, &env);
    for (identity, source) in [
        (
            crate::AuthorIdentity {
                author: author.clone(),
                ..clean.clone()
            },
            "asserted",
        ),
        (
            crate::AuthorIdentity {
                principal: author,
                ..clean
            },
            "claim_principal",
        ),
    ] {
        let options = crate::CollectionOptions {
            add: vec!["source.rs".to_owned()],
            author: "fixture".to_owned(),
            identity: Some(identity),
            ..Default::default()
        };
        assert!(matches!(
            workspace.collection("sample-unit", "files", &options, temp.path()),
            Err(PmRustError::IdentityCredentials { identity_source }) if identity_source == source
        ));
        assert_eq!((fs::read(&item)?, fs::read(&history)?), before);
    }
    Ok(())
}

/// A confirmed stale SDK refusal suggests explicit takeover and leaves the claim intact.
#[test]
fn stale_claim_refusal_suggests_explicit_takeover() -> Result<(), Box<dyn std::error::Error>> {
    let (_temp, pm_root) = root(&settings("sample-", "toon", 1800))?;
    create_item(&pm_root, request())?;
    let claim = OwnershipItem {
        id: "sample-unit".to_owned(),
        author: "first-holder".to_owned(),
        timestamp: Some(TS.to_owned()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    ownership_item(&pm_root, &claim, true)?;
    let item = pm_root.join("tasks/sample-unit.toon");
    let history = pm_root.join("history/sample-unit.jsonl");
    let before = (fs::read(&item)?, fs::read(&history)?);
    let Err(PmRustError::OwnershipRefusal { context, .. }) = ownership_item(
        &pm_root,
        &OwnershipItem {
            author: "other".to_owned(),
            timestamp: Some("2026-08-11T10:06:30.183Z".to_owned()),
            ..claim
        },
        true,
    ) else {
        return Err("expected the stale foreign-claim refusal".into());
    };
    assert_eq!(context["claimed_by"], "first-holder");
    assert_eq!(context["claim_activity"]["stale_policy"]["stale"], true);
    assert!(
        context["next_steps"]
            .to_string()
            .contains("--takeover-stale")
    );
    assert_eq!((fs::read(item)?, fs::read(history)?), before);
    Ok(())
}

/// Neither explicit nor scoped SDK principals may reach lock, item, session or history.
#[test]
fn private_sdk_principals_refuse_before_storage() -> Result<(), Box<dyn std::error::Error>> {
    let (_temp, pm_root) = root(&settings("sample-", "toon", 1800))?;
    create_item(&pm_root, request())?;
    let workspace = crate::Workspace::discover(&pm_root)?;
    let claim = OwnershipItem {
        id: "sample-unit".into(),
        author: "fixture".into(),
        timestamp: Some(TS.into()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    let item = pm_root.join("tasks/sample-unit.toon");
    let history = pm_root.join("history/sample-unit.jsonl");
    workspace.start_task(&claim, &crate::OwnershipOptions::default())?;
    assert_eq!(workspace.get(&claim.id)?.metadata.status, "in_progress");
    let pause = OwnershipItem {
        force: true,
        ..claim.clone()
    };
    let before = (fs::read(&item)?, fs::read(&history)?);
    let session = pm_root.join("runtime/session.json");
    let session_before = fs::read(&session).ok();
    let mut identity =
        crate::AuthorIdentity::resolve(Some("fixture"), None, &std::collections::BTreeMap::new());
    for principal in [
        "https://fixture:synthetic-secret@example.invalid",
        "custom:fixture%40sample.invalid",
    ] {
        identity.principal = principal.to_owned();
        let options = crate::OwnershipOptions {
            identity: Some(identity.clone()),
            ..Default::default()
        };
        for result in [
            workspace.claim_with_options(&claim, &options).map(|_| ()),
            identity.with(|| workspace.claim(&claim)).map(|_| ()),
            workspace.pause_task(&pause, &options).map(|_| ()),
            identity
                .with(|| workspace.pause_task(&pause, &crate::OwnershipOptions::default()))
                .map(|_| ()),
        ] {
            assert!(matches!(
                result,
                Err(PmRustError::IdentityCredentials {
                    identity_source: "claim_principal"
                })
            ));
        }
        assert_eq!((fs::read(&item)?, fs::read(&history)?), before);
        assert_eq!(fs::read(&session).ok(), session_before);
        assert!(!pm_root.join("locks/sample-unit.lock").exists());
    }
    Ok(())
}

/// A successor can publish after reclamation; a paused writer's old snapshot must be discarded.
#[test]
fn reclaimed_session_writer_cannot_replace_new_attribution()
-> Result<(), Box<dyn std::error::Error>> {
    let (_temp, pm_root) = root("{}")?;
    let (ready, paused) = std::sync::mpsc::channel();
    std::thread::scope(|scope| -> Result<(), Box<dyn std::error::Error>> {
        let (resume, resumed) = std::sync::mpsc::channel();
        let root = &pm_root;
        let old = scope.spawn(move || {
            mutate_session_state(root, false, &mut |state| {
                state.insert("old".into(), Value::Bool(true));
                assert!(ready.send(()).is_ok());
                resumed
                    .recv()
                    .map_err(|_| invalid_mutation("session fixture canceled"))
            })
        });
        paused.recv()?;
        let lock = pm_root.join("locks/session-state.lock");
        let mut receipt: Value = serde_json::from_slice(&fs::read(&lock)?)?;
        receipt["created_at"] = serde_json::json!("2000-01-01T00:00:00Z");
        fs::write(lock, receipt.to_string())?;
        let new = mutate_session_state(&pm_root, false, &mut |state| {
            state.insert("new".into(), Value::Bool(true));
            Ok(())
        });
        resume.send(())?;
        new?;
        let error = old
            .join()
            .map_err(|_| "paused writer panicked")?
            .err()
            .ok_or("expired writer published")?;
        assert!(error.to_string().contains("lease expired or was replaced"));
        Ok(())
    })?;
    let session = pm_root.join("runtime/session.json");
    let state: Value = serde_json::from_slice(&fs::read(&session)?)?;
    assert_eq!(state, serde_json::json!({"new":true}));
    let (resume, resumed) = std::sync::mpsc::channel::<()>();
    drop(resume);
    let aborted = mutate_session_state(&pm_root, false, &mut |snapshot| {
        snapshot.clear();
        resumed
            .recv()
            .map_err(|_| invalid_mutation("session fixture canceled"))
    });
    assert!(aborted.is_err());
    assert_eq!(serde_json::from_slice::<Value>(&fs::read(session)?)?, state);
    assert!(!pm_root.join("locks/session-state.lock").exists());
    Ok(())
}

/// A session lease that expires between attempts is replaced using the new attempt's clock.
#[test]
fn session_acquisition_refreshes_the_clock_on_retry() -> Result<(), Box<dyn std::error::Error>> {
    let (_temp, pm_root) = root("{}")?;
    let ttl = 1;
    let _incumbent = acquire_lock_attempt(
        &pm_root,
        "session-state",
        "session-state",
        ttl,
        LockReclaim::Guarded,
        "2026-08-07T10:06:30.000Z",
    )?;
    assert!(matches!(
        acquire_session_lock(&pm_root, ttl, lock_retry(0), || TS.to_owned()),
        Err(PmRustError::LockConflict { .. })
    ));
    let retried = std::cell::Cell::new(false);
    let attempts = std::cell::Cell::new(0);
    let expired = "2026-08-07T10:06:31.001Z";
    let clock = || {
        attempts.set(attempts.get() + 1);
        if retried.get() { expired } else { TS }.to_owned()
    };
    let acquired = acquire_session_lock(&pm_root, ttl, || !retried.replace(true), clock)?;
    assert!(retried.get());
    assert_eq!(attempts.get(), 2);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&acquired.path)?)?["created_at"],
        expired
    );
    Ok(())
}

/// Reclaiming the session lock preserves a live item's longer lease.
#[test]
fn session_acquisition_honors_the_incumbent_ttl() -> Result<(), Box<dyn std::error::Error>> {
    let (_temp, pm_root) = root("{}")?;
    let incumbent = acquire_lock_attempt(
        &pm_root,
        "session-state",
        "unit-agent",
        7200,
        LockReclaim::Guarded,
        TS,
    )?;
    let raw = fs::read(&incumbent.path)?;
    let after_default = "2026-08-07T10:36:31.183Z";
    let path = &incumbent.path;
    assert!(matches!(
        acquire_session_lock(&pm_root, 1800, lock_retry(0), || after_default.to_owned()),
        Err(PmRustError::LockConflict { .. })
    ));
    assert_eq!(fs::read(path)?, raw);
    let replacement = acquire_session_lock(&pm_root, 1800, lock_retry(0), || {
        "2026-08-07T12:06:31.183Z".to_owned()
    })?;
    let receipt: Value = serde_json::from_slice(&fs::read(&replacement.path)?)?;
    assert_eq!(receipt["ttl_seconds"], 1800);
    assert_eq!(receipt["owner"], "session-state");
    drop(incumbent);
    assert!(replacement.path.exists());
    Ok(())
}

/// Item writers respect a longer session lease on the shared lock path.
#[test]
fn item_acquisition_honors_the_session_lease() -> Result<(), Box<dyn std::error::Error>> {
    let (_temp, pm_root) = root("{}")?;
    let incumbent = acquire_session_lock(&pm_root, 1800, lock_retry(0), || TS.to_owned())?;
    let path = &incumbent.path;
    let raw = fs::read(path)?;
    for timestamp in ["2026-08-07T10:07:31.183Z", "2026-08-07T10:36:30.183Z"] {
        assert!(matches!(
            acquire_lock_attempt(
                &pm_root,
                "session-state",
                "unit-agent",
                60,
                LockReclaim::Forced,
                timestamp
            ),
            Err(PmRustError::LockConflict { .. })
        ));
        assert_eq!(fs::read(path)?, raw);
    }
    let expired = "2026-08-07T10:36:30.184Z";
    let lock = acquire_lock_attempt(
        &pm_root,
        "session-state",
        "unit-agent",
        60,
        LockReclaim::Forced,
        expired,
    )?;
    let receipt: Value = serde_json::from_slice(&fs::read(&lock.path)?)?;
    assert_eq!(receipt["ttl_seconds"], 60);
    assert_eq!(receipt["owner"], "unit-agent");
    drop(incumbent);
    assert!(lock.path.exists());
    Ok(())
}

/// Alternate names honor the session TTL only when they resolve to the same lease.
#[cfg(any(unix, windows))]
#[test]
fn item_acquisition_recognizes_an_aliased_session_lease() -> Result<(), Box<dyn std::error::Error>>
{
    let (_temp, pm_root) = root("{}")?;
    let incumbent = acquire_session_lock(&pm_root, 1800, lock_retry(0), || TS.to_owned())?;
    let raw = fs::read(&incumbent.path)?;
    File::options()
        .write(true)
        .open(&incumbent.path)?
        .set_modified(SystemTime::now() - Duration::from_secs(61))?;
    let alias = incumbent.path.with_file_name("Session-State.lock");
    if !alias.exists() {
        fs::hard_link(&incumbent.path, &alias)?;
    }
    let after_item_ttl = "2026-08-07T10:07:31.183Z";
    assert!(matches!(
        acquire_lock_attempt(
            &pm_root,
            "Session-State",
            "writer",
            60,
            LockReclaim::Forced,
            after_item_ttl
        ),
        Err(PmRustError::LockConflict { .. })
    ));
    assert_eq!(fs::read(&alias)?, raw);
    assert_eq!(fs::read(&incumbent.path)?, raw);

    let distinct = incumbent.path.with_file_name("distinct.lock");
    fs::write(&distinct, &raw)?;
    let lock = acquire_lock_attempt(
        &pm_root,
        "distinct",
        "writer",
        60,
        LockReclaim::Forced,
        after_item_ttl,
    )?;
    assert_eq!(lock.path, distinct);
    assert_ne!(fs::read(&distinct)?, raw);
    assert_eq!(fs::read(&incumbent.path)?, raw);
    Ok(())
}

/// An old undated shared receipt requires an override and is replaced under force.
#[test]
fn unusable_shared_receipt_is_expired_and_replaced_under_force()
-> Result<(), Box<dyn std::error::Error>> {
    let (_temp, pm_root) = root("{}")?;
    let incumbent = acquire_session_lock(&pm_root, 1800, lock_retry(0), || TS.to_owned())?;
    let path = &incumbent.path;
    let mut receipt: Value = serde_json::from_slice(&fs::read(path)?)?;
    receipt["created_at"] = serde_json::json!("unknown");
    let raw = serde_json::to_vec(&receipt)?;
    fs::write(path, &raw)?;
    fs::File::options()
        .write(true)
        .open(path)?
        .set_modified(UNIX_EPOCH)?;
    let refused = acquire_lock_attempt(
        &pm_root,
        "session-state",
        "unit-agent",
        60,
        LockReclaim::Guarded,
        TS,
    )
    .err()
    .ok_or("expected undated receipt refusal")?;
    assert!(matches!(
        refused,
        PmRustError::OwnershipRefusal { ref context, .. }
            if context["code"] == "stale_lock_requires_override"
    ));
    assert_eq!(fs::read(path)?, raw);
    let replacement = acquire_lock_attempt(
        &pm_root,
        "session-state",
        "unit-agent",
        60,
        LockReclaim::Forced,
        TS,
    )?;
    let replaced: Value = serde_json::from_slice(&fs::read(&replacement.path)?)?;
    assert_eq!(replaced["owner"], "unit-agent");
    Ok(())
}

/// A status fence refusal leaves the earlier forced start claim durable.
#[test]
fn forced_start_records_its_durable_claim_on_status_fence_conflict()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root(&settings("sample-", "toon", 1800))?;
    create_item(&pm_root, request())?;
    let workspace = crate::Workspace::discover(&pm_root)?;
    let request = OwnershipItem {
        id: "sample-unit".into(),
        author: "alpha".into(),
        timestamp: Some(TS.into()),
        message: None,
        force: true,
        if_available: false,
        provenance_role: None,
    };
    let lock_path = pm_root.join("locks/sample-unit.lock");
    BEFORE_FENCED_RECOVERY.set(Some(Box::new(move || {
        BEFORE_FENCED_RECOVERY.set(Some(Box::new(move || {
            assert!(fs::write(lock_path, "replacement lease").is_ok());
        })));
    })));
    let result = workspace.start_task(&request, &crate::OwnershipOptions::default());
    assert!(
        matches!(result, Err(PmRustError::CommandRefusal { context, .. })
        if context["code"] == "lock_conflict" && context["completed_step"] == "claim")
    );
    let item = workspace.get("sample-unit")?;
    assert_eq!(item.metadata.extra["assignee"], "alpha");
    assert_eq!(item.metadata.status, "open");
    Ok(())
}

/// Even an unreclaimed session lease cannot authorize publication beyond its TTL.
#[test]
fn expired_session_lease_refuses_its_own_staged_write() -> Result<(), Box<dyn std::error::Error>> {
    let (_temp, pm_root) = root("{}")?;
    let lock = acquire_lock_attempt(
        &pm_root,
        "session-state",
        "session-state",
        1,
        LockReclaim::Forced,
        TS,
    )?;
    let staged = pm_root.join("prepared");
    let path = pm_root.join("runtime/session.json");
    fs::write(&staged, "expired")?;
    let result = publish_session_state(&pm_root, lock, 1, &staged, &path);
    assert!(
        matches!(result, Err(PmRustError::CommandRefusal { detail, context, .. })
            if detail.contains("lease expired") && context["code"] == SESSION_PUBLICATION_CONFLICT)
    );
    assert!(!path.exists());
    Ok(())
}

/// A truncated session snapshot survives both committed ownership mutations.
#[test]
fn committed_ownership_preserves_invalid_session_snapshot() -> Result<(), Box<dyn std::error::Error>>
{
    let (_temp, pm_root) = root(&settings("sample-", "toon", 1800))?;
    create_item(&pm_root, request())?;
    let workspace = crate::Workspace::discover(&pm_root)?;
    let session = pm_root.join("runtime/session.json");
    let truncated = br#"{"focused_item":"sample-other","semantic_attribution":{"#;
    fs::write(&session, truncated)?;
    let request = OwnershipItem {
        id: "sample-unit".into(),
        author: "fixture".into(),
        timestamp: Some(TS.into()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    let history = pm_root.join("history/sample-unit.jsonl");
    for action in ["claim", "release"] {
        let result = if action == "claim" {
            workspace.claim(&request)?
        } else {
            workspace.release(&request)?
        };
        assert_eq!(
            result.warnings,
            [format!("{action}_semantic_attribution_unrecorded")]
        );
        assert!(result.suggestions[0].contains("is saved"));
        assert_eq!(fs::read(&session)?, truncated);
        assert_eq!(
            workspace
                .get("sample-unit")?
                .metadata
                .extra
                .contains_key("assignee"),
            action == "claim"
        );
        let lines = fs::read_to_string(&history)?;
        let record: Value = crate::strict_json::from_str(lines.lines().last().ok_or("history")?)?;
        assert_eq!(record["op"], action);
    }
    Ok(())
}

/// Lease loss after commit only requires reconciling the derived session attribution.
#[test]
fn committed_claim_reports_replaced_session_lease() -> Result<(), Box<dyn std::error::Error>> {
    let (_temp, pm_root) = root(&settings("sample-", "toon", 1800))?;
    create_item(&pm_root, request())?;
    let workspace = crate::Workspace::discover(&pm_root)?;
    let session = pm_root.join("runtime/session.json");
    fs::write(&session, r#"{"value":"original"}"#)?;
    REPLACE_SESSION_LEASE.set(true);
    let receipt = workspace.claim(&OwnershipItem {
        id: "sample-unit".into(),
        author: "fixture".into(),
        timestamp: Some(TS.into()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    })?;
    assert_eq!(receipt.warnings, ["claim_semantic_attribution_unrecorded"]);
    let suggestion = &receipt.suggestions[0];
    assert!(suggestion.contains("claim of sample-unit is saved"));
    assert!(suggestion.contains("reconcile only the session's active-item attribution"));
    assert_eq!(
        workspace.get("sample-unit")?.metadata.extra["assignee"],
        "fixture"
    );
    assert_eq!(fs::read_to_string(session)?, r#"{"value":"original"}"#);
    assert_eq!(
        fs::read_to_string(pm_root.join("locks/session-state.lock"))?,
        "successor lease"
    );
    Ok(())
}

/// Losing access to the publication gate discards the staged snapshot and preserves prior bytes.
#[test]
fn busy_session_publication_gate_preserves_snapshot() -> Result<(), Box<dyn std::error::Error>> {
    let (_temp, pm_root) = root(&settings("sample-", "toon", 1800))?;
    create_item(&pm_root, request())?;
    let workspace = crate::Workspace::discover(&pm_root)?;
    let claim = OwnershipItem {
        id: "sample-unit".into(),
        author: "fixture".into(),
        timestamp: Some(TS.into()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    let mut receipt = workspace.claim(&claim)?;
    let runtime = pm_root.join("runtime");
    fs::create_dir_all(&runtime)?;
    let session = runtime.join("session.json");
    let original = r#"{"value":"original"}"#;
    fs::write(&session, original)?;
    let mut held = None;
    let result = mutate_session_state(&pm_root, false, &mut |state| {
        state.insert("value".into(), serde_json::json!("replacement"));
        held = Some(acquire_cleanup_gate(
            &pm_root.join("locks"),
            "session-state",
            30,
        ));
        Ok(())
    });
    let gate = held.ok_or("mutation did not reach publication")??;
    let error = result
        .err()
        .ok_or("session publication unexpectedly succeeded")?;
    assert!(matches!(&error, PmRustError::CommandRefusal { context, .. }
        if context["code"] == "session_attribution_publication_conflict"));
    crate::ownership::append_attribution_warning(&mut receipt, "claim", &error);
    assert_eq!(receipt.warnings, ["claim_semantic_attribution_unrecorded"]);
    assert!(receipt.suggestions[0].contains("claim of sample-unit is saved"));
    assert!(
        receipt.suggestions[0].contains("reconcile only the session's active-item attribution")
    );
    assert!(!receipt.suggestions[0].to_lowercase().contains("retry"));
    assert_eq!(
        workspace.get("sample-unit")?.metadata.extra["assignee"],
        "fixture"
    );
    assert_eq!(fs::read_to_string(&session)?, original);
    assert!(
        fs::read_dir(&runtime)?
            .collect::<Result<Vec<_>, _>>()?
            .iter()
            .all(|entry| !entry.file_name().to_string_lossy().ends_with(".tmp"))
    );
    drop(gate);
    let lease = pm_root.join("locks/session-state.lock.gate-lease");
    let broken = mutate_session_state(&pm_root, false, &mut |_| {
        assert!(fs::remove_file(&lease).is_ok());
        assert!(fs::create_dir(&lease).is_ok());
        Ok(())
    });
    assert!(matches!(broken, Err(PmRustError::Io { .. })));
    assert_eq!(fs::read_to_string(&session)?, original);
    fs::remove_dir(lease)?;
    assert!(workspace.claim(&claim)?.warnings.is_empty());
    let state: Value = serde_json::from_slice(&fs::read(session)?)?;
    assert!(
        state["semantic_attribution"]
            .to_string()
            .contains("sample-unit")
    );
    Ok(())
}

/// A live session writer publishes its staged snapshot once transient contention clears.
#[test]
fn session_publication_waits_for_transient_cleanup_gate() -> Result<(), Box<dyn std::error::Error>>
{
    let (_temp, pm_root) = root("{}")?;
    let locks = pm_root.join("locks");
    // Inject the retry decision so the test does not depend on the real 250 ms
    // publication deadline: the first attempt observes contention and the next
    // attempt must succeed once the gate is released.
    let budget = std::cell::Cell::new(1_u8);
    inject_publication_retry(move || {
        let remaining = budget.get();
        budget.set(remaining.saturating_sub(1));
        remaining > 0
    });
    let result = mutate_session_state(&pm_root, false, &mut |state| {
        TRANSIENT_PUBLICATION_GATE.replace(Some(acquire_cleanup_gate(
            &locks,
            "session-state",
            30,
        )?));
        state.insert("published".into(), Value::Bool(true));
        Ok(())
    });
    assert!(TRANSIENT_PUBLICATION_GATE.take().is_none());
    result?;
    let state: Value = serde_json::from_slice(&fs::read(pm_root.join("runtime/session.json"))?)?;
    assert_eq!(state, serde_json::json!({"published":true}));
    Ok(())
}

/// Saved selection and forced-release results invite only derived-state repair.
#[test]
fn ownership_gate_warning_never_replays_a_committed_command()
-> Result<(), Box<dyn std::error::Error>> {
    let (_temp, pm_root) = root(&settings("sample-", "toon", 1800))?;
    create_item(&pm_root, request())?;
    let mut extra_item = request();
    extra_item.id = "sample-other".into();
    create_item(&pm_root, extra_item)?;
    let workspace = crate::Workspace::discover(&pm_root)?;
    let mut item = OwnershipItem {
        id: String::new(),
        author: "fixture".into(),
        timestamp: Some(TS.into()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    let selection = crate::SelectionOptions {
        assignee_filter: Some("unassigned".into()),
        ..Default::default()
    };
    HOLD_PUBLICATION_GATE.set(true);
    let claimed = workspace.claim_next(&item, &crate::OwnershipOptions::default(), &selection)?;
    assert_eq!(
        claimed["warnings"][0],
        "claim_semantic_attribution_unrecorded"
    );
    item.id = claimed["id"].as_str().ok_or("claimed id")?.into();
    let unclaimed = ["sample-unit", "sample-other"]
        .into_iter()
        .find(|id| *id != item.id)
        .ok_or("other item")?;
    assert!(
        workspace
            .get(unclaimed)?
            .metadata
            .extra
            .get("assignee")
            .is_none()
    );
    assert_eq!(
        workspace.get(&item.id)?.metadata.extra["assignee"],
        "fixture"
    );

    assert!(workspace.claim(&item)?.warnings.is_empty());
    item.author = "maintainer".into();
    item.force = true;
    HOLD_PUBLICATION_GATE.set(true);
    let released = workspace.release(&item)?;
    assert_eq!(
        released.warnings,
        ["release_semantic_attribution_unrecorded"]
    );
    assert!(
        workspace
            .get(&item.id)?
            .metadata
            .extra
            .get("assignee")
            .is_none()
    );
    let claim_suggestions: Vec<String> = serde_json::from_value(claimed["suggestions"].clone())?;
    for (action, suggestions) in [
        ("claim", &claim_suggestions),
        ("release", &released.suggestions),
    ] {
        assert!(suggestions.iter().any(|guidance| {
            guidance.contains(&format!("{action} of {} is saved", item.id))
                && guidance.contains("reconcile only the session's active-item attribution")
        }));
        for guidance in suggestions {
            for unsafe_text in ["retry", "--next", "--assignee-filter", "--force", "pm "] {
                assert!(!guidance.to_lowercase().contains(unsafe_text), "{guidance}");
            }
        }
    }

    // The owner's release changes their existing attribution when publication succeeds.
    item.id = unclaimed.to_owned();
    item.force = false;
    assert!(workspace.claim(&item)?.warnings.is_empty());
    let session = pm_root.join("runtime/session.json");
    let saved = fs::read(&session)?;
    HOLD_PUBLICATION_GATE.set(true);
    assert_eq!(
        workspace.release(&item)?.warnings,
        ["release_semantic_attribution_unrecorded"]
    );
    assert_eq!(fs::read(&session)?, saved);
    assert!(workspace.release(&item)?.warnings.is_empty());
    assert_ne!(fs::read(session)?, saved);
    Ok(())
}

/// A failed sync after session rename leaves visible bytes and a durability warning.
#[cfg(unix)]
#[test]
fn session_parent_sync_failure_reports_visible_attribution_with_unknown_durability()
-> Result<(), Box<dyn std::error::Error>> {
    let (temp, tracker) = root(&settings("sample-", "toon", 1800))?;
    create_item(&tracker, request())?;
    let pm_root = temp.path().join("tracker-alias");
    std::os::unix::fs::symlink(tracker, &pm_root)?;
    let workspace = crate::Workspace::discover(&pm_root)?;
    let item = OwnershipItem {
        id: "sample-unit".into(),
        author: "fixture".into(),
        timestamp: Some(TS.into()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    assert!(workspace.claim(&item)?.warnings.is_empty());
    let session = workspace.pm_root().join("runtime/session.json");
    assert!(fs::read_to_string(&session)?.contains("sample-unit"));
    FAIL_PARENT_SYNC.replace(Some(session.clone()));
    let released = workspace.release(&item);
    FAIL_PARENT_SYNC.replace(None);
    let released = released?;
    assert_eq!(
        released.warnings,
        ["release_semantic_attribution_durability_unknown"]
    );
    let guidance = &released.suggestions[0];
    assert!(guidance.contains("release of sample-unit is saved"));
    assert!(guidance.contains("may already be visible, and its durability is unknown"));
    assert!(guidance.contains("Check the session's active-item attribution"));
    assert!(!guidance.contains("was not updated"));
    assert!(!guidance.to_lowercase().contains("retry"));
    assert!(
        workspace
            .get("sample-unit")?
            .metadata
            .extra
            .get("assignee")
            .is_none()
    );
    assert_eq!(fs::read_to_string(&session)?, "{}");
    assert!(!pm_root.join("locks/session-state.lock").exists());
    assert!(
        !pm_root
            .join("locks/session-state.lock.stale-cleanup")
            .exists()
    );
    Ok(())
}

/// A native CLI scope may project recovery copies without leaking its registry to later SDK calls.
#[test]
fn sdk_holder_registration_ends_with_the_cli_invocation() {
    let holder = "https://fixture:synthetic-token@example.invalid";
    let display = crate::AuthorIdentity::redact_credentials(holder).into_owned();
    crate::refusal::with_cli_projection(|| {
        let refusal = owner_conflict(Some(holder), display.clone(), serde_json::json!({}));
        assert!(refusal.to_string().contains(&display));
        assert_eq!(
            crate::refusal::diagnostic("synthetic-token", &[]),
            "[redacted]"
        );
    });
    assert_eq!(
        crate::refusal::diagnostic("synthetic-token", &[]),
        "synthetic-token"
    );
}

/// SDK release and pause preserve a replacement holder when the caller's claim ended at close.
#[test]
fn sdk_close_ended_owner_cannot_release_or_pause_replacement()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("{}")?;
    let workspace = crate::Workspace::discover(&pm_root)?;
    workspace.create(request())?;
    let closing = closure_request();
    let owner = OwnershipItem {
        id: closing.id.clone(),
        author: closing.author.clone(),
        timestamp: Some(TS.to_owned()),
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    workspace.claim(&owner)?;
    workspace.close(closing)?;
    let replacement = OwnershipItem {
        author: "replacement".to_owned(),
        force: true,
        ..owner.clone()
    };
    workspace.claim(&replacement)?;
    let before = workspace.get(&owner.id)?;
    let item = pm_root.join("tasks/sample-unit.toon");
    let history = pm_root.join("history/sample-unit.jsonl");
    let snapshot = || -> std::io::Result<_> { Ok((fs::read(&item)?, fs::read(&history)?)) };
    let bytes = snapshot()?;
    let forced = OwnershipItem {
        force: true,
        ..owner
    };
    let released = workspace.release(&forced)?;
    assert_eq!(released.changed_field_count, 0);
    assert_eq!(released.previous_assignee, None);
    assert_eq!(released.item.metadata.extra["assignee"], "replacement");
    assert_eq!(snapshot()?, bytes);
    let options = crate::OwnershipOptions::default();
    let Err(PmRustError::OwnershipRefusal { context, .. }) =
        workspace.pause_task(&forced, &options)
    else {
        return Err("expected close-ended ownership refusal".into());
    };
    assert_eq!(context["code"], "release_claim_ended_by_close");
    assert_eq!(
        workspace.get(&forced.id)?.metadata.status,
        before.metadata.status
    );
    assert_eq!(snapshot()?, bytes);
    Ok(())
}

#[test]
fn writer_lock_expiry_uses_a_strict_millisecond_boundary() {
    let now = "2026-08-22T10:00:00.001Z";
    for (created, expected) in [
        ("2026-08-22T09:59:59.002Z", Some(false)),
        ("2026-08-22T09:59:59.001Z", Some(false)),
        ("2026-08-22T09:59:59.000Z", Some(true)),
        ("not-a-date", None),
    ] {
        let receipt = serde_json::json!({"created_at":created});
        assert_eq!(
            writer_receipt_expired(&receipt, now, 1),
            expected,
            "{created}"
        );
    }
    assert_eq!(writer_receipt_expired(&Value::Null, now, 1), None);
}

#[test]
fn writer_file_age_keeps_unknown_future_and_exact_ttl() {
    let ttl = 10;
    let now = UNIX_EPOCH + Duration::from_secs(ttl);
    assert!(!writer_file_expired(Ok(UNIX_EPOCH), now, ttl));
    assert!(writer_file_expired(
        Ok(UNIX_EPOCH),
        // Windows stores system time in steps of 100 nanoseconds.
        now + Duration::from_micros(1),
        ttl
    ));
    assert!(!writer_file_expired(
        Ok(now + Duration::from_secs(1)),
        now,
        ttl
    ));
    assert!(!writer_file_expired(
        Err(std::io::Error::other("missing file age")),
        now,
        ttl
    ));
}

#[test]
fn collection_refuses_unreadable_lock_settings_before_acquisition()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, pm_root) = root("invalid settings")?;
    let options = crate::CollectionOptions {
        author: "fixture".to_owned(),
        add: vec!["src/main.rs".to_owned()],
        ..crate::CollectionOptions::default()
    };
    let edit = crate::collections::prepare("files", &options, &pm_root, &pm_root)?;
    assert!(matches!(
        collection_item(&pm_root, "sample-unit", "files", &options, edit, None),
        Err(PmRustError::InvalidCreateRequest { reason }) if reason.starts_with("invalid settings.json")
    ));
    Ok(())
}

/// Callers of the public SDK cannot replay a credential projection as evidence.
#[test]
fn terminal_retry_sdk_withholds_redacted_evidence() -> Result<(), Box<dyn std::error::Error>> {
    let (directory, pm_root) = root("{}")?;
    let workspace = crate::Workspace::discover(directory.path())?;
    workspace.create(request())?;
    workspace.close(closure_request())?;
    let mut retry = closure_request();
    retry.fields.resolution = Some("https://fixture:test-password@example.invalid".to_owned());
    let Err(PmRustError::CommandRefusal {
        context,
        exit_code: 4,
        ..
    }) = workspace.close(retry)
    else {
        return Err("expected terminal refusal".into());
    };
    let recovery = &context["recovery"];
    assert_eq!(recovery["missing"][0], "--resolution");
    assert!(recovery.get("suggested_retry_args").is_none());
    assert!(recovery.get("suggested_retry").is_none());
    assert!(!context.to_string().contains("test-password"));
    assert!(pm_root.join("tasks/sample-unit.toon").is_file());
    Ok(())
}

/// Check the live document under the lease before even recovering a pending journal.
#[test]
fn update_guard_precedes_journal_recovery_under_lock() -> Result<(), Box<dyn std::error::Error>> {
    let (directory, pm_root) = root(&mutation_settings(0))?;
    let workspace = crate::Workspace::discover(directory.path())?;
    let initial = workspace.create(request())?;
    let update: UpdateItem = serde_json::from_value(serde_json::json!({
        "id":"sample-unit", "author":"unit-agent", "timestamp":TS
    }))?;
    let options = UpdateOptions {
        expect_hash: Some(format!("unit={}", initial.after_hash.to_uppercase())),
        resolution: Some(" first\nsecond ".to_owned()),
        ..UpdateOptions::default()
    };
    for (id, hash, code) in [
        ("sample-unit", "not-a-hash", Some("expect_hash_invalid")),
        ("sample-missing", initial.after_hash.as_str(), None),
    ] {
        let rejected = workspace.update_with_options(
            UpdateItem {
                id: id.to_owned(),
                ..update.clone()
            },
            &UpdateOptions {
                expect_hash: Some(hash.to_owned()),
                ..UpdateOptions::default()
            },
        );
        match rejected {
            Err(PmRustError::CommandRefusal { context, .. }) if code.is_some() => {
                assert_eq!(context["code"].as_str(), code);
            }
            Err(PmRustError::ItemNotFound { id: missing }) if code.is_none() => {
                assert_eq!(missing, id);
            }
            other => return Err(format!("unexpected guarded update result: {other:?}").into()),
        }
    }
    let written = workspace.update_with_options(update.clone(), &options)?;
    assert_eq!(written.item.metadata.extra["resolution"], "first\nsecond");
    let journal = pending_cross_operation_journal(&pm_root, "comment")?;
    let snapshot = || -> std::io::Result<_> {
        Ok((
            fs::read(pm_root.join("tasks/sample-unit.toon"))?,
            fs::read(pm_root.join("history/sample-unit.jsonl"))?,
            fs::read(&journal)?,
        ))
    };
    let before = snapshot()?;
    let lock = acquire_lock(&pm_root, "sample-unit", "incumbent", &locks(1800), false, 0)?;
    assert!(matches!(
        workspace.update_with_options(update.clone(), &options),
        Err(PmRustError::LockConflict { .. })
    ));
    drop(lock);
    let Err(PmRustError::CommandRefusal {
        exit_code: 4,
        context,
        ..
    }) = workspace.update_with_options(update.clone(), &options)
    else {
        return Err("expected revision conflict".into());
    };
    assert_eq!(context["code"], "item_revision_conflict");
    assert_eq!(context["expected_revision"], initial.after_hash);
    assert_eq!(context["current_revision"], written.after_hash);
    assert_eq!(
        context["details"]["changes_since"][0]["fields"],
        serde_json::json!(["resolution"])
    );
    assert_eq!(snapshot()?, before);

    fs::write(pm_root.join("history/sample-unit.jsonl"), "{malformed}\n")?;
    let corrupt = snapshot()?;
    let Err(PmRustError::CommandRefusal { context, .. }) =
        crate::refusal::with_cli_projection(|| workspace.update_with_options(update, &options))
    else {
        return Err("expected a stale guard even with unreadable history".into());
    };
    assert_eq!(context["code"], "item_revision_conflict");
    assert!(context.get("details").is_none());
    assert!(context.get("examples").is_none());
    assert_eq!(snapshot()?, corrupt);
    Ok(())
}

/// Recovery advances the live item after a valid first guard, without applying the new update.
#[test]
fn update_guard_reports_completed_journal_recovery() -> Result<(), Box<dyn std::error::Error>> {
    let (directory, pm_root) = root(&mutation_settings(0))?;
    let workspace = crate::Workspace::discover(directory.path())?;
    let initial = workspace.create(request())?;
    let journal = pending_cross_operation_journal(&pm_root, "comment")?;
    let update = serde_json::from_value(serde_json::json!({
        "id":"sample-unit", "author":"unit-agent", "timestamp":TS, "title":"Rejected title"
    }))?;
    let options = UpdateOptions {
        expect_hash: Some(initial.after_hash.clone()),
        ..UpdateOptions::default()
    };
    let Err(PmRustError::CommandRefusal {
        exit_code: 4,
        detail,
        context,
    }) = workspace.update_with_options(update, &options)
    else {
        return Err("expected a conflict after recovery".into());
    };
    assert!(!journal.exists());
    let stored = workspace.get("sample-unit")?;
    assert_eq!(stored.metadata.title, initial.item.metadata.title);
    assert_eq!(
        stored.metadata.extra["comments"][0]["text"],
        "Recovered comment"
    );
    assert_eq!(
        fs::read_to_string(pm_root.join("history/sample-unit.jsonl"))?
            .lines()
            .count(),
        2
    );
    assert_eq!(context["code"], "item_revision_conflict");
    assert_eq!(context["expected_revision"], initial.after_hash);
    assert_eq!(
        context["current_revision"],
        history::document_hash(&OrderedDocument::from_document(&stored))
    );
    assert!(
        detail.contains("Recovery completed an earlier write"),
        "{detail}"
    );
    assert!(detail.contains("requested update was not applied"));
    assert!(!detail.contains("Nothing was written"));
    Ok(())
}

/// Both SDK refusal variants expose only the documented stale-lease context.
#[test]
fn stale_lease_sdk_context_has_only_documented_fields() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path();
    let path = root.to_str().ok_or("UTF-8 tracker path")?;
    let expected = ["pm", "--pm-path", path, "gc", "--scope", "locks"];
    let refusal = || {
        stale_ownership_lock_refusal(
            root,
            "sample-unit",
            &Ok(
                serde_json::json!({"created_at":"2000-01-01T00:00:00Z","ttl_seconds":1,"id":"sample-unit","pid":0,"owner":"fixture"}),
            ),
            TS,
        )
    };
    let PmRustError::OwnershipRefusal { context, .. } = refusal() else {
        return Err("expected SDK ownership refusal".into());
    };
    let PmRustError::CommandRefusal {
        context: partial, ..
    } = crate::completed_step_failure(refusal(), "sample-unit", "close")
    else {
        return Err("expected SDK partial failure".into());
    };
    for context in [context, partial] {
        let steps = context["next_steps"].as_array().ok_or("SDK next steps")?;
        assert!(
            steps.windows(2).any(|pair| {
                crate::parse_recovery_command(pair[0].as_str().unwrap_or_default())
                    .is_some_and(|argv| argv == expected)
                    && pair[1] == "Add --dry-run to preview cleanup."
            }),
            "{steps:?}"
        );
        for step in steps
            .iter()
            .filter_map(Value::as_str)
            .filter(|step| step.starts_with("pm "))
        {
            assert!(crate::parse_recovery_command(step).is_some(), "{step:?}");
        }
        let fields = context.as_object().ok_or("refusal context object")?;
        assert!(
            fields.keys().all(|field| matches!(
                field.as_str(),
                "code"
                    | "required"
                    | "next_steps"
                    | "why"
                    | "details"
                    | "item_id"
                    | "completed_step"
            )),
            "{context}"
        );
    }
    Ok(())
}
