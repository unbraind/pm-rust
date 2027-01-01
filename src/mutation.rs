//! Crash-recoverable Rust-native item mutations.

use serde_json::Map;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read as _, Seek as _, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use toon_format::{ToonError, encode_default, needs_quoting};

use crate::error::PmRustError;
use crate::history::{self, EMPTY_DOCUMENT_HASH, OrderedDocument};
use crate::item::{ItemDocument, ItemMetadata};

pub(crate) mod claim_activity;
mod duplicate_mark;
mod ended_state;
mod revision;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Input accepted by the first native mutation surface.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CreateItem {
    /// Explicit stable identifier, including the configured project prefix.
    pub id: String,
    /// Human-readable title.
    pub title: String,
    /// Optional human-readable description.
    #[serde(default)]
    pub description: String,
    /// Canonical built-in item type.
    #[serde(rename = "type")]
    pub item_type: String,
    /// Runtime lifecycle state.
    #[serde(default = "default_status")]
    pub status: String,
    /// Priority from zero through four.
    #[serde(default = "default_priority")]
    pub priority: u8,
    /// Tags, canonicalized by sorting and deduplication.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Long-form Markdown body.
    #[serde(default)]
    pub body: String,
    /// Asserted mutation author.
    pub author: String,
    /// Optional deterministic timestamp; current UTC is used when absent.
    #[serde(default)]
    pub timestamp: Option<String>,
    /// Optional history message.
    #[serde(default)]
    pub message: Option<String>,
    /// Argv-derived provenance role recorded in the create-history entry.
    #[serde(default)]
    pub provenance_role: Option<String>,
    /// Permit removal of a lock whose receipt age exceeds the configured TTL.
    #[serde(default)]
    pub force_stale_lock: bool,
}

/// Explicit-author ownership mutation shared by claim and release.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OwnershipItem {
    /// Stable identifier of the existing item.
    pub id: String,
    /// Asserted author; also the claim principal for this slice.
    pub author: String,
    /// Optional deterministic UTC clock, no later than the current UTC instant.
    /// Future values are rejected before lock acquisition or journal recovery.
    pub timestamp: Option<String>,
    /// Optional history message.
    pub message: Option<String>,
    /// Override a foreign owner or terminal claim and recover stale locks.
    pub force: bool,
    /// Treat a foreign claim as a successful no-op (claim only).
    pub if_available: bool,
    /// Optional argv-derived history role.
    pub provenance_role: Option<String>,
}

/// Published compact ownership receipt plus the complete SDK document.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OwnershipResult {
    /// Complete document after the operation.
    #[serde(skip)]
    pub item: ItemDocument,
    /// Canonical identifier.
    pub id: String,
    /// Current lifecycle status.
    pub status: String,
    /// Number of ownership fields reported changed.
    pub changed_field_count: usize,
    /// Atomic claim-start lifecycle transition, when requested.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<Value>,
    /// Published immutable closing summary, when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub close_reason: Option<String>,
    /// Published ownership warnings.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Claim holder, including a skipped foreign claim.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claimed_by: Option<String>,
    /// Author releasing the ownership.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub released_by: Option<String>,
    /// Previous owner, or null when absent.
    pub previous_assignee: Option<String>,
    /// Whether an override was requested.
    pub forced: bool,
    /// Present only for a skipped claim.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<bool>,
    /// Published recovery suggestions.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub suggestions: Vec<String>,
}

/// Durable result of a native create transaction.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CreateResult {
    /// Created canonical item.
    pub item: ItemDocument,
    /// Item path relative to the tracker root.
    #[serde(serialize_with = "serialize_portable_path")]
    pub item_path: PathBuf,
    /// History path relative to the tracker root.
    #[serde(serialize_with = "serialize_portable_path")]
    pub history_path: PathBuf,
    /// SHA-256 hash of the canonical post-create document.
    pub after_hash: String,
}

/// Request accepted by the native update mutation surface.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateItem {
    /// Exact stable identifier of the item to mutate.
    pub id: String,
    /// Replacement human-readable title, when provided.
    #[serde(default)]
    pub title: Option<String>,
    /// Replacement human-readable description, when provided.
    #[serde(default)]
    pub description: Option<String>,
    /// Replacement runtime lifecycle state, when provided.
    #[serde(default)]
    pub status: Option<String>,
    /// Replacement priority from zero through four, when provided.
    #[serde(default)]
    pub priority: Option<u8>,
    /// Replacement canonicalized tag list, when provided.
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// Replacement long-form Markdown body, when provided.
    #[serde(default)]
    pub body: Option<String>,
    /// Asserted mutation author.
    pub author: String,
    /// Optional deterministic timestamp; current UTC is used when absent.
    #[serde(default)]
    pub timestamp: Option<String>,
    /// Optional history message; omitted from the record when absent.
    #[serde(default)]
    pub message: Option<String>,
    /// Argv-derived provenance role recorded in the history entry.
    #[serde(default)]
    pub provenance_role: Option<String>,
    /// Permit removal of a lock whose receipt age exceeds the configured TTL.
    #[serde(default)]
    pub force_stale_lock: bool,
}

/// Optional revision precondition and closure evidence for a single item update.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct UpdateOptions {
    /// Observed item hash, optionally qualified with the target item ID.
    pub expect_hash: Option<String>,
    /// Replacement resolution summary.
    pub resolution: Option<String>,
    /// Replacement expected outcome.
    pub expected_result: Option<String>,
    /// Replacement observed outcome.
    pub actual_result: Option<String>,
    /// The author comes from the environment or the settings and not from the
    /// caller, so the recovery commands of a refusal leave it out.
    pub author_resolved: bool,
}

/// Request accepted by the native comment-append mutation surface.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CommentItem {
    /// Exact stable identifier of the item to mutate.
    pub id: String,
    /// Non-empty comment text appended as the newest row.
    pub text: String,
    /// Asserted mutation author.
    pub author: String,
    /// Optional deterministic timestamp; current UTC is used when absent.
    #[serde(default)]
    pub timestamp: Option<String>,
    /// Optional history message; omitted from the record when absent.
    #[serde(default)]
    pub message: Option<String>,
    /// Argv-derived provenance role recorded in the history entry.
    #[serde(default)]
    pub provenance_role: Option<String>,
    /// Permit removal of a lock whose receipt age exceeds the configured TTL.
    #[serde(default)]
    pub force_stale_lock: bool,
}

/// Request accepted by the native close mutation surface.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CloseItem {
    /// Exact stable identifier of the item to close.
    pub id: String,
    /// Author-controlled closing summary; blank permits a field fallback or disabled policy.
    #[serde(default)]
    pub reason: String,
    /// Asserted mutation author.
    pub author: String,
    /// Optional deterministic timestamp; current UTC is used when absent.
    #[serde(default)]
    pub timestamp: Option<String>,
    /// Argv-derived provenance role recorded in the history entry.
    #[serde(default)]
    pub provenance_role: Option<String>,
    /// Published inline closure fields and validation controls.
    #[serde(default, flatten)]
    pub fields: CloseFields,
    /// Permit removal of a lock whose receipt age exceeds the configured TTL.
    #[serde(default)]
    pub force_stale_lock: bool,
}

/// Optional fields accepted by the published single-item close command.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CloseFields {
    /// Trimmed resolution summary, also a fallback closing reason.
    pub resolution: Option<String>,
    /// Trimmed expected outcome.
    pub expected_result: Option<String>,
    /// Trimmed observed outcome.
    pub actual_result: Option<String>,
    /// Actual completion clock, accepting ISO/date, now or a relative token.
    pub completed_at: Option<String>,
    /// Canonical duplicate target, validated before mutation.
    pub duplicate_of: Option<String>,
    /// History message, also a fallback closing reason.
    pub message: Option<String>,
    /// Closure evidence validation mode, defaulting to tracker governance.
    pub validate_close: Option<String>,
    /// Approved ownership or repeat-close override.
    #[serde(default)]
    pub force: bool,
    /// The author comes from the environment or the settings and not from the
    /// caller, so the recovery commands of a refusal leave it out.
    #[serde(default)]
    pub author_resolved: bool,
}

/// Durable result of a native update, comment, or close transaction.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MutationResult {
    /// Number of changed fields in the update, excluding the automatic timestamp.
    #[serde(skip)]
    pub update_changed_field_count: usize,
    /// Compact published close receipt, absent on other mutation kinds.
    #[serde(skip)]
    pub close_receipt: Option<Value>,
    /// Published close field names, retained for composition counts.
    #[serde(skip)]
    pub close_changed_fields: Vec<String>,
    /// What an update reports beside its item, such as the closure evidence it cleared.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// The claim of another principal that an update cleared with the end of the item.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub released_claim: Option<Value>,
    /// Post-mutation canonical item.
    pub item: ItemDocument,
    /// Item path relative to the tracker root.
    #[serde(serialize_with = "serialize_portable_path")]
    pub item_path: PathBuf,
    /// History path relative to the tracker root.
    #[serde(serialize_with = "serialize_portable_path")]
    pub history_path: PathBuf,
    /// SHA-256 hash of the canonical post-mutation document.
    pub after_hash: String,
}

/// Serializes a relative result path with platform-independent separators.
#[inline]
fn serialize_portable_path<S>(path: &Path, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    serializer.serialize_str(&path.to_string_lossy().replace('\\', "/"))
}

#[derive(Debug, Deserialize)]
struct MutationSettings {
    #[serde(default)]
    id_prefix: String,
    #[serde(default = "default_item_format")]
    item_format: String,
    #[serde(default)]
    locks: LockSettings,
    #[serde(default)]
    governance: OwnershipGovernance,
    #[serde(default)]
    mutation_guard: Option<claim_activity::MutationGuard>,
}

#[derive(Debug, Default, Deserialize)]
struct OwnershipGovernance {
    #[serde(default)]
    preset: String,
    #[serde(default)]
    force_required_for_stale_lock: Option<bool>,
    #[serde(default)]
    ownership_enforcement: String,
    #[serde(default)]
    require_close_reason: Option<bool>,
}

impl OwnershipGovernance {
    /// Resolves ownership policy using the same preset precedence as published pm.
    fn policy(&self) -> &str {
        match self.preset.as_str() {
            "minimal" => "none",
            "strict" => "strict",
            "custom" if !self.ownership_enforcement.is_empty() => &self.ownership_enforcement,
            _ => "warn",
        }
    }

    /// Resolves whether expired lock recovery needs an explicit force override.
    fn stale_requires_force(&self) -> bool {
        match self.preset.as_str() {
            "minimal" => false,
            "custom" => self.force_required_for_stale_lock.unwrap_or(true),
            _ => true,
        }
    }
}

#[derive(Debug, Deserialize)]
struct LockSettings {
    #[serde(default = "default_lock_ttl")]
    ttl_seconds: u64,
    #[serde(default)]
    wait_ms: u64,
}

impl Default for LockSettings {
    /// Builds lock settings with the canonical default time-to-live.
    fn default() -> Self {
        Self {
            ttl_seconds: default_lock_ttl(),
            wait_ms: 0,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct LockPayload {
    id: String,
    pid: u32,
    owner: String,
    created_at: String,
    ttl_seconds: u64,
    token: String,
    #[serde(flatten)]
    identity: Value,
}

struct ItemLock {
    path: PathBuf,
    raw: String,
    observed: Option<GateObservation>,
    /// Configured contention wait for publication while this item lease is held.
    wait_ms: u64,
}

/// Releases a kernel gate lease independently of inherited file descriptors.
struct GateLease(File);

impl Drop for GateLease {
    /// Unlocks before close so a forked child cannot prolong a completed lease.
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Retains the metadata and native identity of one observed gate or owner file.
struct GateObservation {
    metadata: fs::Metadata,
    #[cfg(windows)]
    identity: (u64, u64),
}

impl GateObservation {
    /// Captures identity from the opened owner file rather than a second pathname lookup.
    fn from_file(file: File) -> std::io::Result<Self> {
        let metadata = file.metadata();
        #[cfg(windows)]
        let observed = metadata.and_then(|metadata| {
            winapi_util::file::information(&file).map(|information| Self {
                metadata,
                identity: (information.volume_serial_number(), information.file_index()),
            })
        });
        #[cfg(not(windows))]
        let observed = metadata.map(|metadata| Self { metadata });
        // Retaining a Windows owner handle would leave removal pending and
        // prevent immediate recreation while an earlier guard is still alive.
        drop(file);
        observed
    }

    /// Reads age and identity from the same open directory handle on Windows.
    fn read(path: &Path) -> std::io::Result<Self> {
        #[cfg(windows)]
        {
            let handle = same_file::Handle::from_path(path)?;
            handle.as_file().try_clone().and_then(Self::from_file)
        }
        #[cfg(not(windows))]
        {
            let metadata = fs::metadata(path)?;
            Ok(Self { metadata })
        }
    }
}

impl Drop for ItemLock {
    /// Removes the lock only when its ownership token and file identity are unchanged.
    fn drop(&mut self) {
        if fs::read_to_string(&self.path).is_ok_and(|raw| raw == self.raw)
            && lock_identity_unchanged(&self.path, self.observed.as_ref())
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct MutationJournal {
    version: u8,
    id: String,
    item_type: String,
    /// Canonical bytes the item must hold after the mutation.
    item_bytes: String,
    /// The single history line the mutation appends.
    history_bytes: String,
    /// Hash of the pre-mutation item document.
    ///
    /// Recovery uses this to distinguish a crash that left the durable item
    /// still holding the pre-mutation bytes (roll the transaction forward)
    /// from foreign bytes that match neither image (reserve `RecoveryConflict`).
    /// Without it, a crash between the item replace and the history append
    /// blocks every later mutation on the identifier until an operator deletes
    /// the journal by hand.
    ///
    /// Defaulted, not required: a journal written before this field existed
    /// would otherwise fail to deserialize, and both `recover` and
    /// `recover_mutation` would return `RecoveryConflict` for every later
    /// operation on that identifier until an operator deleted the file by hand.
    /// The exposure window is a crash followed by an upgrade. An empty value
    /// matches no real document hash, so an old journal falls through to the
    /// same conflict it would have reached before this field was added, rather
    /// than to a spurious roll-forward.
    #[serde(default)]
    before_item_hash: String,
}

/// Returns the canonical lifecycle status for a create request.
/// Returns the canonical lifecycle status for a new item.
#[must_use]
pub fn default_status() -> String {
    "open".to_owned()
}

/// Returns the canonical neutral priority for a create request.
#[must_use]
pub fn default_priority() -> u8 {
    2
}

/// Returns the only item storage format supported by this compatibility slice.
fn default_item_format() -> String {
    "toon".to_owned()
}

/// Returns the canonical lock lifetime in seconds.
const fn default_lock_ttl() -> u64 {
    1_800
}

/// Constructs a typed validation failure with a stable human-readable reason.
fn invalid(reason: impl Into<String>) -> PmRustError {
    PmRustError::InvalidCreateRequest {
        reason: reason.into(),
    }
}

/// Constructs a typed mutation-validation failure with a stable reason.
fn invalid_mutation(reason: impl Into<String>) -> PmRustError {
    PmRustError::InvalidMutationRequest {
        reason: reason.into(),
    }
}

/// Reads the mutation settings needed to validate and coordinate a create.
fn read_settings(pm_root: &Path) -> Result<MutationSettings, PmRustError> {
    let path = pm_root.join("settings.json");
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(source) => return Err(PmRustError::Io { path, source }),
    };
    decode_mutation_settings(raw.as_bytes())
}

/// Resolves invalid values in a strictly decoded settings object.
fn decode_mutation_settings(bytes: &[u8]) -> Result<MutationSettings, PmRustError> {
    let mut settings: Value = crate::strict_json::from_slice(bytes)
        .map_err(|error| invalid(format!("invalid settings.json: {error}")))?;
    normalize_mutation_settings(&mut settings);
    serde_json::from_value(settings)
        .map_err(|error| invalid(format!("invalid settings.json: {error}")))
}

/// Checks captured settings through the same typed native schema as writers.
pub(crate) fn validate_preview_settings(bytes: &[u8]) -> Result<(), PmRustError> {
    decode_mutation_settings(bytes).map(|_| ())
}

/// Replaces invalid scalar settings independently and reports whether a fallback was used.
///
/// Callers still validate the outer JSON document. Absent keys retain the defaults
/// used by native trackers that predate the corresponding settings.
#[doc(hidden)]
pub fn normalize_mutation_settings(settings: &mut Value) -> bool {
    let Some(settings) = settings.as_object_mut() else {
        return false;
    };
    let mut warned = false;
    for (key, valid, default) in [
        (
            "id_prefix",
            Value::is_string as fn(&Value) -> bool,
            serde_json::json!("pm-"),
        ),
        ("author_default", Value::is_string, serde_json::json!("")),
        ("item_format", valid_item_format, serde_json::json!("toon")),
        (
            "locks",
            Value::is_object,
            serde_json::json!({"ttl_seconds":default_lock_ttl(),"wait_ms":3000}),
        ),
        ("workflow", Value::is_object, serde_json::json!({})),
        (
            "governance",
            Value::is_object,
            serde_json::json!({"preset":"minimal"}),
        ),
        ("mutation_guard", Value::is_object, serde_json::json!({})),
    ] {
        warned |= fallback_setting(settings, key, valid, default);
    }
    if let Some(locks) = settings.get_mut("locks").and_then(Value::as_object_mut) {
        warned |= normalize_lock_number(locks, "ttl_seconds", default_lock_ttl());
        warned |= normalize_lock_number(locks, "wait_ms", 3000);
    }
    if let Some(governance) = settings
        .get_mut("governance")
        .and_then(Value::as_object_mut)
    {
        for (key, valid, default) in [
            (
                "preset",
                valid_governance_preset as fn(&Value) -> bool,
                serde_json::json!("minimal"),
            ),
            (
                "force_required_for_stale_lock",
                Value::is_boolean,
                Value::Bool(true),
            ),
            (
                "ownership_enforcement",
                valid_ownership_enforcement,
                serde_json::json!("warn"),
            ),
            ("require_close_reason", Value::is_boolean, Value::Bool(true)),
        ] {
            warned |= fallback_setting(governance, key, valid, default);
        }
    }
    if let Some(guard) = settings
        .get_mut("mutation_guard")
        .and_then(Value::as_object_mut)
    {
        for (key, valid, default) in [
            (
                "stale_in_progress_hours",
                claim_activity::valid_threshold as fn(&Value) -> bool,
                serde_json::json!(claim_activity::default_threshold()),
            ),
            (
                "require_attributed_author",
                Value::is_boolean,
                Value::Bool(false),
            ),
            (
                "secret_guard",
                valid_secret_guard,
                serde_json::json!("advise"),
            ),
        ] {
            warned |= fallback_setting(guard, key, valid, default);
        }
    }
    warned
}

/// Updates an explicitly stored invalid setting, leaving missing settings absent.
fn fallback_setting(
    settings: &mut serde_json::Map<String, Value>,
    key: &str,
    valid: fn(&Value) -> bool,
    default: Value,
) -> bool {
    if let Some(value) = settings.get_mut(key)
        && !valid(value)
    {
        *value = default;
        return true;
    }
    false
}

/// Treats integral decimal and exponent spellings as ordinary lock settings.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "only nonnegative safe integers are converted"
)]
fn normalize_lock_number(
    settings: &mut serde_json::Map<String, Value>,
    key: &str,
    default: u64,
) -> bool {
    let Some(value) = settings.get_mut(key) else {
        return false;
    };
    let number = value
        .as_f64()
        .filter(|number| (0.0..=9_007_199_254_740_991.0).contains(number) && number.fract() == 0.0);
    *value = serde_json::json!(number.map_or(default, |number| number as u64));
    number.is_none()
}

fn valid_item_format(value: &Value) -> bool {
    matches!(value.as_str(), Some("toon" | "json_markdown"))
}

fn valid_governance_preset(value: &Value) -> bool {
    matches!(
        value.as_str(),
        Some("minimal" | "default" | "strict" | "custom")
    )
}

fn valid_ownership_enforcement(value: &Value) -> bool {
    matches!(value.as_str(), Some("none" | "warn" | "strict"))
}

fn valid_secret_guard(value: &Value) -> bool {
    matches!(value.as_str(), Some("off" | "advise" | "block"))
}

/// Maps a canonical built-in item type to its tracker directory.
fn type_folder(item_type: &str) -> Option<&'static str> {
    match item_type {
        "Epic" => Some("epics"),
        "Feature" => Some("features"),
        "Task" => Some("tasks"),
        "Chore" => Some("chores"),
        "Issue" => Some("issues"),
        "Decision" => Some("decisions"),
        "Event" => Some("events"),
        "Reminder" => Some("reminders"),
        "Milestone" => Some("milestones"),
        "Meeting" => Some("meetings"),
        "Plan" => Some("plans"),
        _ => None,
    }
}

/// Validates the deliberately narrow native create contract.
fn validate_request(
    request: &CreateItem,
    settings: &MutationSettings,
) -> Result<&'static str, PmRustError> {
    if request.id.is_empty()
        || !request
            .id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        || request.id.starts_with('-')
        || request.id.ends_with('-')
    {
        return Err(invalid(
            "id must use lowercase ASCII letters, digits, and interior hyphens",
        ));
    }
    if !settings.id_prefix.is_empty() && !request.id.starts_with(&settings.id_prefix) {
        return Err(invalid(format!(
            "id must start with configured prefix {}",
            settings.id_prefix
        )));
    }
    for (field, value) in [
        ("title", request.title.as_str()),
        ("type", request.item_type.as_str()),
        ("status", request.status.as_str()),
        ("author", request.author.as_str()),
    ] {
        if value.trim().is_empty() {
            return Err(invalid(format!("{field} must not be empty")));
        }
    }
    crate::AuthorIdentity::validate_credentials(&request.author, "--author")?;
    if request.priority > 4 {
        return Err(invalid("priority must be between 0 and 4"));
    }
    let folder = type_folder(&request.item_type).ok_or_else(|| {
        invalid("the first mutation slice supports canonical built-in item types only")
    })?;
    if settings.item_format != "toon" {
        return Err(invalid(
            "the first mutation slice supports item_format toon only",
        ));
    }
    Ok(folder)
}

/// Formats the current UTC instant in canonical millisecond RFC 3339 form.
#[must_use]
pub fn now_iso() -> String {
    let now = OffsetDateTime::now_utc();
    format_timestamp(now, i64::from(now.year()))
}

/// Formats UTC calendar fields with the published four-digit or signed extended ISO year.
fn format_timestamp(value: OffsetDateTime, year: i64) -> String {
    let (sign, width) = if (0..=9999).contains(&year) {
        ("", 4)
    } else if year < 0 {
        ("-", 6)
    } else {
        ("+", 6)
    };
    format!(
        "{sign}{:0width$}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        year.unsigned_abs(),
        u8::from(value.month()),
        value.day(),
        value.hour(),
        value.minute(),
        value.second(),
        value.millisecond()
    )
}

/// Requires a non-empty RFC 3339 timestamp expressed explicitly in UTC.
///
/// # Errors
///
/// Returns [`PmRustError::InvalidCreateRequest`] when the value is empty, does not
/// end with `Z`, or cannot be parsed as RFC 3339.
pub fn validate_timestamp(value: &str) -> Result<(), PmRustError> {
    if value.trim().is_empty()
        || !value.ends_with('Z')
        || OffsetDateTime::parse(value, &Rfc3339).is_err()
    {
        return Err(invalid("timestamp must be a non-empty UTC RFC 3339 value"));
    }
    Ok(())
}

/// Rejects a future UTC mutation timestamp. Format validation is handled separately.
///
/// # Errors
/// Returns [`PmRustError::InvalidMutationRequest`] when the timestamp is in the future.
pub fn reject_future_timestamp(timestamp: &str) -> Result<(), PmRustError> {
    if timestamp.ends_with('Z')
        && OffsetDateTime::parse(timestamp, &Rfc3339)
            .is_ok_and(|value| value > OffsetDateTime::now_utc())
    {
        return Err(invalid_mutation("timestamp must not be in the future"));
    }
    Ok(())
}

/// Generates a process-local collision-resistant suffix for files and request correlation.
pub(crate) fn unique_token() -> String {
    let nanos = OffsetDateTime::now_utc().unix_timestamp_nanos();
    format!(
        "{}-{nanos}-{}",
        process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

/// Publishes new durable bytes without replacing an existing target.
fn atomic_write(path: &Path, contents: &str) -> Result<(), PmRustError> {
    // `let..else` and `if let` instead of `.ok_or_else(..)`/`.map_err(..)` avoid
    // per-instantiation closure functions the coverage gate counts separately.
    let Some(parent) = path.parent() else {
        return Err(invalid("target path has no parent"));
    };
    if let Err(source) = fs::create_dir_all(parent) {
        return Err(PmRustError::Io {
            path: parent.to_path_buf(),
            source,
        });
    }
    let Some(file_name) = path.file_name().and_then(|value| value.to_str()) else {
        return Err(invalid("target filename is not UTF-8"));
    };
    let temporary = parent.join(format!(".{file_name}.{}.tmp", unique_token()));
    atomic_write_with_temporary(path, &temporary, contents)
}

/// Opens an explicit private path and delegates no-replace publication.
fn atomic_write_with_temporary(
    path: &Path,
    temporary: &Path,
    contents: &str,
) -> Result<(), PmRustError> {
    let file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temporary)
    {
        Ok(file) => file,
        Err(source) => {
            return Err(PmRustError::Io {
                path: temporary.to_path_buf(),
                source,
            });
        }
    };
    commit_temporary(file, temporary, path, contents)
}

/// Flushes a private file, publishes it by hard link, and durably syncs the commit.
fn commit_temporary(
    mut file: File,
    temporary: &Path,
    path: &Path,
    contents: &str,
) -> Result<(), PmRustError> {
    // `match` instead of the two `.map_err(..)` closures avoids
    // per-instantiation closure functions the coverage gate counts separately.
    let write_sync = file
        .write_all(contents.as_bytes())
        .and_then(|()| file.sync_all());
    let publication = match write_sync {
        Ok(()) => match fs::hard_link(temporary, path) {
            Ok(()) => Ok(()),
            Err(source) => Err(PmRustError::Io {
                path: path.to_path_buf(),
                source,
            }),
        },
        Err(source) => Err(PmRustError::Io {
            path: temporary.to_path_buf(),
            source,
        }),
    };
    #[cfg(not(unix))]
    let published_sync = match file.sync_all() {
        Ok(()) => Ok(()),
        Err(source) => Err(PmRustError::Io {
            path: path.to_path_buf(),
            source,
        }),
    };
    // The target hard link is the commit point. Close the original handle before
    // removing its private name because Windows does not permit unlinking it open.
    drop(file);
    let _ = fs::remove_file(temporary);
    publication?;
    #[cfg(unix)]
    {
        sync_parent(path)
    }
    #[cfg(not(unix))]
    {
        published_sync
    }
}

/// Publishes replacement bytes over an existing durable target.
fn atomic_replace(path: &Path, contents: &str) -> Result<(), PmRustError> {
    replace_with(path, contents, publish_replacement)
}

/// Stages and flushes bytes before the caller enters its publication critical section.
fn replace_with(
    path: &Path,
    contents: &str,
    publish: impl FnOnce(&Path, &Path) -> Result<(), PmRustError>,
) -> Result<(), PmRustError> {
    // `let..else`/`if let` instead of `.ok_or_else(..)`/`.map_err(..)` avoid
    // per-instantiation closure functions the coverage gate counts separately.
    let Some(parent) = path.parent() else {
        return Err(invalid("target path has no parent"));
    };
    if let Err(source) = fs::create_dir_all(parent) {
        return Err(PmRustError::Io {
            path: parent.to_path_buf(),
            source,
        });
    }
    let Some(file_name) = path.file_name().and_then(|value| value.to_str()) else {
        return Err(invalid("target filename is not UTF-8"));
    };
    let temporary = parent.join(format!(".{file_name}.{}.tmp", unique_token()));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|source| PmRustError::Io {
            path: temporary.clone(),
            source,
        })?;
    let result =
        stage_temporary(file, &temporary, contents).and_then(|()| publish(&temporary, path));
    if result.is_err() {
        // A failed stage or publish must not leave the private temporary
        // behind: repeated failures would accumulate `.<name>.<token>.tmp`
        // files in the item or history directory forever. `commit_temporary`
        // already upholds the opposite invariant, and the test suite asserts
        // no `.tmp` files remain after a failure.
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Writes and durably flushes one private temporary file's contents.
fn stage_temporary(mut file: File, temporary: &Path, contents: &str) -> Result<(), PmRustError> {
    // `match` instead of `.map_err(..)` avoids a per-instantiation closure
    // function the coverage gate counts separately.
    match file
        .write_all(contents.as_bytes())
        .and_then(|()| file.sync_all())
    {
        Ok(()) => Ok(()),
        Err(source) => Err(PmRustError::Io {
            path: temporary.to_path_buf(),
            source,
        }),
    }
}

/// Atomically moves staged bytes onto their durable target path.
fn publish_replacement(temporary: &Path, path: &Path) -> Result<(), PmRustError> {
    rename_replacement(temporary, path)?;
    sync_replacement(path)
}

/// Installs the new bytes at the target before attempting the durability sync.
fn rename_replacement(temporary: &Path, path: &Path) -> Result<(), PmRustError> {
    // std::fs::rename replaces existing files on both Unix and Windows.
    // Unlinking first exposes an absent item to lock-free readers and loses
    // the destination if publication fails. Keep the destination until rename.
    // `if let` instead of `.map_err(..)` avoids a per-instantiation closure
    // function the coverage gate counts separately.
    if let Err(source) = fs::rename(temporary, path) {
        return Err(PmRustError::Io {
            path: path.to_path_buf(),
            source,
        });
    }
    Ok(())
}

/// Makes the new target name durable on platforms that sync parent directories.
// Only Unix can fail here; other platforms keep the same signature so callers stay portable.
#[cfg_attr(not(unix), allow(clippy::unnecessary_wraps))]
fn sync_replacement(path: &Path) -> Result<(), PmRustError> {
    #[cfg(unix)]
    {
        sync_parent(path)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

/// Checks an unterminated history tail before the caller publishes any changes. `pending`
/// tells that a journal still holds a change of the item, which the repeated command records.
fn history_append_separator(
    pm_root: &Path,
    path: &Path,
    id: &str,
    pending: bool,
) -> Result<&'static str, PmRustError> {
    let tail = match read_unterminated_history_tail(path) {
        Ok(Some(tail)) => tail,
        Ok(None) => return Ok(""),
        Err(source) => {
            return Err(PmRustError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    let tail = String::from_utf8_lossy(
        tail.rsplit(|byte| *byte == b'\n')
            .next()
            .unwrap_or_default(),
    );
    let tail = crate::orientation::trim_control(&tail);
    if tail.is_empty()
        || tail.starts_with('{')
            && serde_json::from_str::<&serde_json::value::RawValue>(tail).is_ok()
    {
        return Ok("\n");
    }
    let repairs = crate::refusal::mutation_recovery_scope(pm_root).and_then(|scope| {
        [
            &["--salvage-tail", "--dry-run"][..],
            &["--salvage-tail"],
            &["--append-only"],
        ]
        .into_iter()
        .map(|flags| {
            let repair = ["history-repair", id]
                .into_iter()
                .chain(flags.iter().copied());
            let mut args = scope.clone();
            args.extend(repair.map(str::to_owned));
            crate::replay_command("pm", &args)
        })
        .collect::<Option<Vec<_>>>()
    });
    let mut detail = format!(
        "The last line of the history of {id} is incomplete because an earlier write was cut off, so {id} was not changed."
    );
    let next_steps = if let Some([preview, salvage, repair]) = repairs.as_deref() {
        use std::fmt::Write as _;
        let preview = format!(
            "Run {preview} to see what is removed: the incomplete line, and no complete record. When it refuses, restore the history from version control or a backup instead."
        );
        // Another record of the pending change would make the repeated command store it twice.
        let (with, steps) = if pending {
            (
                salvage.clone(),
                vec![
                    preview,
                    format!(
                        "Run {salvage} to remove it, then repeat the command. It records the change that is still pending."
                    ),
                ],
            )
        } else {
            (
                format!("{salvage} and {repair}"),
                vec![
                    preview,
                    format!("Run {salvage} to remove it."),
                    format!(
                        "Run {repair}, then repeat the command. It records a change the item already holds and its history does not, and changes nothing when there is none."
                    ),
                ],
            )
        };
        let _ = write!(
            detail,
            " Repair the history with {with}, or restore it when the salvage refuses, then repeat the command."
        );
        steps
    } else {
        vec!["Restore the history from version control or a backup before retrying.".to_owned()]
    };
    Err(crate::collections::refusal(
        detail,
        1,
        serde_json::json!({
            "code": "history_tail_incomplete",
            "required": "The history must end with a complete record before another one is added.",
            "why": "An entry written behind an incomplete line continues that line, and neither can be read any more.",
            "next_steps": next_steps,
        }),
    ))
}

/// Reads a history only when it is a file whose last byte is no line break.
fn read_unterminated_history_tail(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    let ends = match fs::metadata(path) {
        // The durable append handles anything but a file through the existing I/O recovery path.
        Ok(metadata) if !metadata.is_file() || metadata.len() == 0 => return Ok(None),
        Ok(_) => File::open(path).and_then(|mut file| {
            let mut last = [0];
            file.seek(SeekFrom::End(-1))
                .and_then(|_| file.read_exact(&mut last))
                .map(|()| last == [b'\n'])
        }),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => Err(error),
    };
    match ends {
        Ok(true) => Ok(None),
        Ok(false) => fs::read(path).map(Some),
        Err(error) => Err(error),
    }
}

/// Reads a history as it is stored, also when its last line was cut off inside a character.
fn read_history_bytes(path: &Path) -> Result<Vec<u8>, PmRustError> {
    match fs::read(path) {
        Ok(bytes) => Ok(bytes),
        Err(source) if source.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(source) => Err(PmRustError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// What a history still lacks of the record of a pending transaction. A record that was cut
/// off while it was written is continued, so the change is recorded once.
fn missing_history(
    pm_root: &Path,
    path: &Path,
    id: &str,
    stored: &[u8],
    record: &str,
) -> Result<Vec<u8>, PmRustError> {
    let record = record.as_bytes();
    if stored.ends_with(record) {
        return Ok(Vec::new());
    }
    let last = stored
        .rsplit(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default();
    if !last.is_empty() && record.starts_with(last) {
        return Ok(record[last.len()..].to_vec());
    }
    history_append_separator(pm_root, path, id, true)
        .map(|separator| [separator.as_bytes(), record].concat())
}

/// Durably appends one history record, creating the stream when absent.
fn append_history_line(path: &Path, separator: &str, line: &[u8]) -> Result<(), PmRustError> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|source| PmRustError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    // `match` instead of the write/sync `.map_err(..)` avoids a
    // per-instantiation closure function the coverage gate counts separately.
    let bytes = if separator.is_empty() {
        std::borrow::Cow::Borrowed(line)
    } else {
        std::borrow::Cow::Owned([separator.as_bytes(), line].concat())
    };
    let written = match file.write_all(&bytes).and_then(|()| file.sync_all()) {
        Ok(()) => Ok(()),
        Err(source) => Err(PmRustError::Io {
            path: path.to_path_buf(),
            source,
        }),
    };
    drop(file);
    written?;
    #[cfg(unix)]
    {
        sync_parent(path)
    }
    #[cfg(not(unix))]
    {
        Ok(())
    }
}

/// How a writer is authorized to replace a stale receipt.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LockReclaim {
    /// Require an explicit override.
    Guarded,
    /// Tracker governance allows ordinary stale locks to be reclaimed.
    Automatic,
    /// The caller explicitly requested stale-lock recovery.
    Forced,
}

/// Acquires an item lock within the resolved budget; zero permits one immediate attempt.
/// Confirmed owner death permits early reclamation. The writer gives incomplete
/// receipts time to finish and requires an explicit override for unreadable leases.
fn acquire_lock(
    pm_root: &Path,
    id: &str,
    owner: &str,
    settings: &MutationSettings,
    force_stale: bool,
    wait_ms: u64,
) -> Result<ItemLock, PmRustError> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        || id.starts_with('-')
        || id.ends_with('-')
    {
        return Err(invalid_mutation(
            "id must use ASCII letters, digits, and interior hyphens",
        ));
    }
    let reclaim = if force_stale {
        LockReclaim::Forced
    } else if settings.governance.stale_requires_force() {
        LockReclaim::Guarded
    } else {
        LockReclaim::Automatic
    };
    let mut lock = wait_for_lock(id, lock_retry(wait_ms), || {
        #[cfg(test)]
        tests::ITEM_LOCK_ATTEMPTS.with(|attempts| attempts.set(attempts.get() + 1));
        // All item writers share these leases. Mutation timestamps belong to history.
        acquire_lock_attempt(
            pm_root,
            id,
            owner,
            settings.locks.ttl_seconds,
            reclaim,
            &now_iso(),
        )
    })?;
    lock.wait_ms = wait_ms;
    Ok(lock)
}

/// Waits before retrying lock contention while the fixed budget remains.
fn lock_retry(wait_ms: u64) -> impl FnMut() -> bool {
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    move || {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(25)));
        true
    }
}

/// Waits before retrying publication-gate contention, with a test-injected budget.
///
/// Publication retries succeed as soon as the competing gate holder releases,
/// so the wall-clock budget only decides how long to keep trying. Tests inject
/// the decision so a descheduled CI thread cannot outlast a real deadline while
/// the gate is already free; production keeps the fixed budget.
fn publication_retry(wait_ms: u64) -> Box<dyn FnMut() -> bool> {
    #[cfg(test)]
    if let Some(retry) = tests::take_publication_retry() {
        return retry;
    }
    Box::new(lock_retry(wait_ms))
}

/// Retries only lock contention, propagating other failures immediately.
fn wait_for_lock<T>(
    id: &str,
    mut retry: impl FnMut() -> bool,
    mut attempt: impl FnMut() -> Result<T, PmRustError>,
) -> Result<T, PmRustError> {
    loop {
        match attempt() {
            Err(PmRustError::LockConflict { .. }) => {}
            result => return result,
        }
        if !retry() {
            return Err(PmRustError::LockConflict { id: id.to_owned() });
        }
    }
}

/// Resolves a bounded environment wait budget before falling back to tracker settings.
fn lock_wait_budget(raw: Option<&str>, fallback: u64) -> u64 {
    raw.map(str::trim)
        .filter(|raw| !raw.is_empty() && raw.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|value| *value <= 9_007_199_254_740_991)
        .unwrap_or(fallback)
}

/// Attempts one immediate lock acquisition, optionally reclaiming an expired
/// unchanged owner.
fn acquire_lock_attempt(
    pm_root: &Path,
    id: &str,
    owner: &str,
    ttl_seconds: u64,
    reclaim: LockReclaim,
    timestamp: &str,
) -> Result<ItemLock, PmRustError> {
    let locks = pm_root.join("locks");
    // `if let` instead of `.map_err(..)` avoids a per-instantiation closure
    // function the coverage gate counts separately.
    if let Err(source) = fs::create_dir_all(&locks) {
        return Err(PmRustError::Io {
            path: locks.clone(),
            source,
        });
    }
    let path = locks.join(format!("{id}.lock"));
    let payload = LockPayload {
        id: id.to_owned(),
        pid: process::id(),
        owner: owner.to_owned(),
        created_at: timestamp.to_owned(),
        ttl_seconds,
        token: unique_token(),
        identity: crate::lock_owner::capture(),
    };
    let raw = format!(
        "{}\n",
        // This concrete structure has no fallible custom serializers.
        serde_json::to_string_pretty(&payload).unwrap_or_default()
    );
    let _gate = acquire_cleanup_gate(&locks, id, ttl_seconds)?;
    create_or_reclaim_lock(pm_root, &path, &raw, id, ttl_seconds, reclaim, timestamp)
}

/// Holds off native lease replacement while the current holder publishes.
fn fence_item(
    pm_root: &Path,
    id: &str,
    lock: &ItemLock,
    ttl: u64,
) -> Result<CleanupGate, PmRustError> {
    let locks = pm_root.join("locks");
    // Other writers can briefly hold this gate while checking our lease.
    // Preserve the existing short wait for immediate-acquisition callers.
    let wait_ms = lock.wait_ms.max(250);
    let gate = wait_for_lock(id, publication_retry(wait_ms), || {
        let result = acquire_cleanup_gate(&locks, id, ttl);
        #[cfg(test)]
        if matches!(result, Err(PmRustError::LockConflict { .. })) {
            tests::release_item_publication_gate(wait_ms);
        }
        result
    })?;
    if fs::read_to_string(&lock.path).as_deref().ok() == Some(lock.raw.as_str())
        && lock_identity_unchanged(&lock.path, lock.observed.as_ref())
    {
        Ok(gate)
    } else {
        Err(PmRustError::LockConflict { id: id.to_owned() })
    }
}

/// Serializes native lock reclamation and session snapshot publication.
struct CleanupGate {
    path: PathBuf,
    _lease: GateLease,
}

impl CleanupGate {
    /// Checks whether this item gate also protects session state on the tracker filesystem.
    fn protects_session_state(&self) -> bool {
        let session = self.path.with_file_name("session-state.lock.stale-cleanup");
        lock_identity_unchanged(&session, GateObservation::read(&self.path).ok().as_ref())
    }
}

impl Drop for CleanupGate {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.path);
    }
}

/// Acquires the same per-item publication gate used by stale-lock reclamation.
fn acquire_cleanup_gate(
    locks: &Path,
    id: &str,
    ttl_seconds: u64,
) -> Result<CleanupGate, PmRustError> {
    #[cfg(target_os = "linux")]
    let path = locks.join(format!("{id}.lock"));
    // Initialization and stale reclamation share one gate, so an unpublished
    // payload can never be mistaken for an expired incumbent.
    let gate = locks.join(format!("{id}.lock.stale-cleanup"));
    // Keep this file permanently: unlinking it would split the advisory lock
    // across two inodes. The kernel releases the lease if a writer crashes.
    let lease_path = gate.with_extension("gate-lease");
    let lease = match OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lease_path)
    {
        Ok(file) => file,
        Err(source) => {
            return Err(PmRustError::Io {
                path: lease_path,
                source,
            });
        }
    };
    if let Err(error) = lease.try_lock() {
        return Err(gate_lease_error(error, lease_path, id));
    }
    let lease = GateLease(lease);
    if let Err(source) = fs::create_dir(&gate) {
        if !lock_contention_error(&source) {
            return Err(PmRustError::Io { path: gate, source });
        }
        let observed = GateObservation::read(&gate).ok();
        let abandoned = observed
            .as_ref()
            .and_then(|observed| observed.metadata.modified().ok())
            .and_then(|modified| SystemTime::now().duration_since(modified).ok())
            .is_some_and(|age| age > Duration::from_secs(ttl_seconds));
        // A crash during lock fsync leaves a fresh, empty gate beside the
        // complete receipt. The kernel lease excludes a live native initializer;
        // confirmed original-process death admits the existing audited recovery
        // before TTL expiry. Unknown owners still require the ordinary policy,
        // and reclaim_stale_gate retains nonempty or replaced gates.
        #[cfg(target_os = "linux")]
        let abandoned = abandoned
            || read_lock_owner(&path).is_ok_and(|(raw, _)| {
                confirmed_dead_owner(&crate::strict_json::from_str(&raw).unwrap_or(Value::Null))
            });
        if !abandoned {
            return Err(PmRustError::LockConflict { id: id.to_owned() });
        }
        if reclaim_stale_gate(&gate, observed.as_ref())
            .and_then(|()| fs::create_dir(&gate))
            .is_err()
        {
            return Err(PmRustError::LockConflict { id: id.to_owned() });
        }
    }
    Ok(CleanupGate {
        path: gate,
        _lease: lease,
    })
}

/// Preserves gate-lease filesystem failures while classifying only a busy lease as contention.
fn gate_lease_error(error: fs::TryLockError, path: PathBuf, id: &str) -> PmRustError {
    match error {
        fs::TryLockError::WouldBlock => PmRustError::LockConflict { id: id.to_owned() },
        fs::TryLockError::Error(source) => PmRustError::Io { path, source },
    }
}

/// Reclaims only the observed directory while the caller holds the gate lease.
///
/// The advisory lease serializes native gate creation, reclamation and release,
/// closing the gap between the identity check and rename. Cleanup touches only
/// the unique tombstone; it never removes a replacement at the shared pathname.
fn reclaim_stale_gate(gate: &Path, observed: Option<&GateObservation>) -> std::io::Result<()> {
    let unchanged = match (observed, GateObservation::read(gate)) {
        (Some(observed), Ok(current)) => same_gate_identity(observed, &current),
        _ => false,
    };
    if !unchanged {
        return Err(std::io::Error::from(ErrorKind::WouldBlock));
    }
    if fs::read_dir(gate)?.next().is_some() {
        return Err(std::io::Error::from(ErrorKind::DirectoryNotEmpty));
    }
    let tombstone = gate.with_file_name(format!(".reclaimed-gate-{}", unique_token()));
    fs::rename(gate, &tombstone).and_then(|()| fs::remove_dir(&tombstone))
}

/// Compares filesystem identity independently of its modification timestamp.
fn same_gate_identity(observed: &GateObservation, current: &GateObservation) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (observed.metadata.dev(), observed.metadata.ino())
            == (current.metadata.dev(), current.metadata.ino())
    }
    #[cfg(windows)]
    {
        observed.identity == current.identity
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

/// Initializes or replaces one lock while its publication gate is held.
fn create_or_reclaim_lock(
    pm_root: &Path,
    path: &Path,
    raw: &str,
    id: &str,
    ttl_seconds: u64,
    reclaim: LockReclaim,
    timestamp: &str,
) -> Result<ItemLock, PmRustError> {
    match create_lock_file(path, raw, id) {
        Ok(lock) => return Ok(lock),
        Err(PmRustError::LockConflict { .. }) => {}
        Err(error) => return Err(error),
    }
    // `match` instead of `.map_err(..)` avoids a per-instantiation closure
    // function the coverage gate counts separately.
    // The same pending-delete window applies to reading the incumbent lock: the
    // create above failed because a lock was there, and the holder may release
    // it before this read runs.
    let incumbent =
        observe_incumbent(path).map_err(|source| observation_error(path, id, source))?;
    let (receipt, exceeds_limits) = match &incumbent.bytes {
        IncumbentBytes::Read(bytes) => {
            let text = String::from_utf8_lossy(bytes);
            let receipt = serde_json::from_str::<Value>(&text);
            let exceeds_limits = receipt.is_err()
                && serde_json::from_str::<&serde_json::value::RawValue>(&text).is_ok();
            (receipt, exceeds_limits)
        }
        #[cfg(unix)]
        IncumbentBytes::PermissionDenied => (
            Err(serde_json::Error::io(ErrorKind::PermissionDenied.into())),
            false,
        ),
    };
    let valid_receipt = lock_receipt_warning(&receipt).is_none();
    let entry = receipt.as_ref().unwrap_or(&Value::Null);
    // Alternate item IDs can name the same lease on case-insensitive filesystems.
    let shared_session = lock_identity_unchanged(
        &path.with_file_name("session-state.lock"),
        Some(&incumbent.identity),
    );
    let ttl = if shared_session {
        recorded_lock_ttl(&receipt).unwrap_or(ttl_seconds)
    } else {
        ttl_seconds
    };
    #[cfg(unix)]
    if incumbent.bytes == IncumbentBytes::PermissionDenied {
        if reclaim == LockReclaim::Forced
            && writer_file_expired(
                incumbent.identity.metadata.modified(),
                SystemTime::now(),
                ttl,
            )
        {
            return replace_incumbent(path, raw, id, &incumbent);
        }
        return Err(PmRustError::LockConflict { id: id.to_owned() });
    }
    // The published writer gives an empty or partially written JSON receipt ten
    // seconds to finish. A complete JSON value with an invalid shape still
    // follows the ordinary stale policy.
    if receipt.is_err()
        && !exceeds_limits
        && !writer_file_expired(
            incumbent.identity.metadata.modified(),
            SystemTime::now(),
            10,
        )
    {
        return Err(PmRustError::LockConflict { id: id.to_owned() });
    }
    #[cfg(target_os = "linux")]
    if confirmed_dead_owner(entry) {
        record_dead_owner(path, entry)?;
        return replace_incumbent(path, raw, id, &incumbent);
    }
    let stale = !(valid_receipt || exceeds_limits)
        || writer_receipt_expired(entry, timestamp, ttl).unwrap_or_else(|| {
            // File age gives live locks an entire TTL and lets unparseable receipts expire.
            writer_file_expired(
                incumbent.identity.metadata.modified(),
                SystemTime::now(),
                ttl,
            )
        });
    if !stale {
        return Err(PmRustError::LockConflict { id: id.to_owned() });
    }
    if reclaim != LockReclaim::Guarded {
        return replace_incumbent(path, raw, id, &incumbent);
    }
    Err(stale_ownership_lock_refusal(
        pm_root, id, &receipt, timestamp,
    ))
}

/// Retains the incumbent identity and any readable bytes.
struct IncumbentLock {
    bytes: IncumbentBytes,
    identity: GateObservation,
}

/// Distinguishes a readable receipt from the Unix permission-denial fallback.
#[derive(PartialEq, Eq)]
enum IncumbentBytes {
    Read(Vec<u8>),
    #[cfg(unix)]
    PermissionDenied,
}

/// Captures a regular incumbent without following a lock-entry symlink.
fn observe_incumbent(path: &Path) -> std::io::Result<IncumbentLock> {
    #[cfg(windows)]
    let identity = {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        // Check the file type and native identity on the same handle. Opening
        // the reparse point preserves the identity of a link for rejection.
        OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .and_then(GateObservation::from_file)?
    };
    #[cfg(not(windows))]
    let identity = GateObservation {
        metadata: fs::symlink_metadata(path)?,
    };
    if !identity.metadata.is_file() {
        return Err(std::io::Error::from(ErrorKind::InvalidInput));
    }
    #[cfg(all(test, unix))]
    let read = tests::INCUMBENT_READ.with(|reader| reader.get()(path));
    #[cfg(not(all(test, unix)))]
    let read = fs::read(path);
    let bytes = incumbent_bytes(read)?;
    Ok(IncumbentLock { bytes, identity })
}

/// Retains Unix permission denial separately for forced recovery of an older
/// unreadable receipt. Sharing violations and device faults keep their I/O codes.
fn incumbent_bytes(read: std::io::Result<Vec<u8>>) -> std::io::Result<IncumbentBytes> {
    match read {
        Ok(bytes) => Ok(IncumbentBytes::Read(bytes)),
        #[cfg(unix)]
        Err(source) if source.kind() == ErrorKind::PermissionDenied => {
            Ok(IncumbentBytes::PermissionDenied)
        }
        Err(source) => Err(source),
    }
}

/// Preserves actual I/O failures and retries contention at either observation.
fn observation_error(path: &Path, id: &str, source: std::io::Error) -> PmRustError {
    if lock_error_is_contention(path, &source) {
        PmRustError::LockConflict { id: id.to_owned() }
    } else {
        PmRustError::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}

/// Removes the observed incumbent and initializes its replacement under the gate.
fn replace_incumbent(
    path: &Path,
    raw: &str,
    id: &str,
    incumbent: &IncumbentLock,
) -> Result<ItemLock, PmRustError> {
    remove_incumbent(path, id, incumbent)?;
    create_lock_file(path, raw, id)
}

/// Rechecks the incumbent's bytes (or read failure) and identity before removal.
fn remove_incumbent(path: &Path, id: &str, incumbent: &IncumbentLock) -> Result<(), PmRustError> {
    let current = observe_incumbent(path).map_err(|source| observation_error(path, id, source))?;
    if current.bytes != incumbent.bytes
        || !same_gate_identity(&incumbent.identity, &current.identity)
    {
        return Err(PmRustError::LockConflict { id: id.to_owned() });
    }
    finish_lock_removal(path, id, fs::remove_file(path))
}

/// Applies the writer TTL in milliseconds when the receipt supplies an age.
fn writer_receipt_expired(entry: &Value, timestamp: &str, ttl_seconds: u64) -> Option<bool> {
    let created = claim_activity::parse_stored_timestamp(entry["created_at"].as_str()?)?;
    let now = claim_activity::parse_stored_timestamp(timestamp).unwrap_or_default();
    Some(i128::from(now - created) > i128::from(ttl_seconds) * 1_000)
}

fn writer_file_expired(
    modified: std::io::Result<SystemTime>,
    now: SystemTime,
    ttl_seconds: u64,
) -> bool {
    modified
        .ok()
        .and_then(|modified| now.duration_since(modified).ok())
        .is_some_and(|age| age > Duration::from_secs(ttl_seconds))
}

/// Rejects malformed lock receipts before inspecting same-host original-process death.
#[cfg(target_os = "linux")]
fn confirmed_dead_owner(value: &Value) -> bool {
    value["id"].is_string()
        && value["pid"].is_number()
        && value["owner"].is_string()
        && value["ttl_seconds"].is_number()
        && value.get("token").is_none_or(|token| {
            token
                .as_str()
                .is_some_and(|token| !crate::orientation::trim_control(token).is_empty())
        })
        && value["created_at"]
            .as_str()
            .and_then(claim_activity::parse_stored_timestamp)
            .is_some()
        && crate::lock_owner::inspect(value) == "dead"
}

/// Persists immutable recovery intent before removing an original owner's receipt.
#[cfg(target_os = "linux")]
fn record_dead_owner(path: &Path, existing: &Value) -> Result<(), PmRustError> {
    let directory = path.with_file_name("recoveries");
    let receipt = directory.join(format!("{}.json", unique_token()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let raw = format!(
        "{}\n",
        serde_json::json!({"event":"owner_dead_recovery_attempt","recorded_at":now_iso(),"lock":existing})
    );
    let write = fs::create_dir_all(&directory)
        .and_then(|()| options.open(&receipt))
        .and_then(|mut file| {
            file.write_all(raw.as_bytes())
                .and_then(|()| file.sync_all())
        });
    match write {
        Ok(()) => {
            #[cfg(test)]
            tests::RECOVERY_SYNC_HOOK.with(|hook| hook.get()(&directory));
            sync_parent(&receipt)?;
            // The recoveries directory itself may have been created above.
            sync_parent(&directory)
        }
        Err(source) => Err(PmRustError::Io {
            path: receipt,
            source,
        }),
    }
}

/// Decides whether a lock-path filesystem error means contention or a fault.
///
/// Contention does not present the same way on every platform, and reading a
/// Windows presentation as a fault is what turns a busy lock into an aborted
/// mutation:
///
/// - `AlreadyExists` is the ordinary case: another writer holds the lock.
/// - `PermissionDenied` is the Windows presentation of the same thing. Windows
///   keeps a deleted file in a *pending delete* state until every handle to it
///   closes, and an open against a file in that state fails with
///   `ERROR_ACCESS_DENIED` rather than with "already exists" or "not found". A
///   writer releasing its lock therefore makes a concurrent writer's open fail
///   with `PermissionDenied` for a moment -- which is contention, precisely.
/// - `NotFound` means the lock, or the directory holding it, disappeared
///   between two of our own calls. The next attempt recreates the directory and
///   retries the create, so this too is a retry rather than a failure.
/// - Windows `ERROR_SHARING_VIOLATION` (32) and `ERROR_LOCK_VIOLATION` (33)
///   mean another handle denies access. Rust leaves these errors uncategorized,
///   so only these exact OS codes are recognized in addition to the kinds above.
///
/// A directory sitting where the lock file belongs is excluded whatever the
/// platform calls it. That is a structural fault and a permanent one, and the
/// platforms disagree about how it presents -- Unix reports `AlreadyExists`
/// then `IsADirectory`, Windows reports `PermissionDenied` -- so the shape of
/// the path decides it rather than the error kind.
///
/// Every remaining case is retried inside the caller's `wait_ms` budget, so a
/// lock that never frees still fails, and it fails as a lock conflict. The
/// residual cost is diagnostic: a `locks` directory that is genuinely
/// unwritable reports a lock conflict after the budget rather than a
/// permissions error. That trade is deliberate -- the common case is
/// contention, and the rare case still fails.
fn lock_error_is_contention(path: &Path, source: &std::io::Error) -> bool {
    if path.is_dir() {
        return false;
    }
    lock_contention_error(source)
}

/// Recognizes transient creation errors shared by lock files and publication gates.
fn lock_contention_error(source: &std::io::Error) -> bool {
    if matches!(
        source.kind(),
        ErrorKind::AlreadyExists | ErrorKind::PermissionDenied | ErrorKind::NotFound
    ) {
        return true;
    }
    #[cfg(windows)]
    {
        lock_sharing_violation(source)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Recognizes the two Windows codes for a file that another handle holds.
#[cfg(windows)]
fn lock_sharing_violation(source: &std::io::Error) -> bool {
    matches!(source.raw_os_error(), Some(32 | 33))
}

/// Creates and initializes a new lock file without replacing another writer.
fn create_lock_file(path: &Path, raw: &str, id: &str) -> Result<ItemLock, PmRustError> {
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => write_lock_file(file, path, raw),
        Err(source) if lock_error_is_contention(path, &source) => {
            Err(PmRustError::LockConflict { id: id.to_owned() })
        }
        Err(source) => Err(PmRustError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Flushes a newly created lock payload before returning its ownership guard.
fn write_lock_file(mut file: File, path: &Path, raw: &str) -> Result<ItemLock, PmRustError> {
    let observed = file.try_clone().and_then(GateObservation::from_file).ok();
    if let Err(source) = file
        .write_all(raw.as_bytes())
        .and_then(|()| file.sync_all())
    {
        drop(file);
        if lock_identity_unchanged(path, observed.as_ref()) {
            let _ = fs::remove_file(path);
        }
        return Err(PmRustError::Io {
            path: path.to_path_buf(),
            source,
        });
    }
    Ok(ItemLock {
        path: path.to_path_buf(),
        raw: raw.to_owned(),
        observed,
        wait_ms: 0,
    })
}

/// Reads owner bytes and identity from one opened file.
#[cfg(any(target_os = "linux", test))]
fn read_lock_owner(path: &Path) -> std::io::Result<(String, GateObservation)> {
    use std::io::Read;

    let mut file = File::open(path)?;
    let mut raw = String::new();
    file.read_to_string(&mut raw)?;
    GateObservation::from_file(file).map(|observed| (raw, observed))
}

/// Refuses replacement files even when their receipt bytes are identical.
fn lock_identity_unchanged(path: &Path, observed: Option<&GateObservation>) -> bool {
    match (observed, GateObservation::read(path)) {
        (Some(observed), Ok(current)) => same_gate_identity(observed, &current),
        _ => false,
    }
}

/// Retries vanished or pending-delete lock observations and persists successful removal.
fn finish_lock_removal(
    path: &Path,
    id: &str,
    result: std::io::Result<()>,
) -> Result<(), PmRustError> {
    match result {
        Err(source) if lock_error_is_contention(path, &source) => {
            Err(PmRustError::LockConflict { id: id.to_owned() })
        }
        Err(source) => Err(PmRustError::Io {
            path: path.to_path_buf(),
            source,
        }),
        Ok(()) => {
            #[cfg(unix)]
            {
                sync_parent(path)
            }
            #[cfg(not(unix))]
            {
                Ok(())
            }
        }
    }
}

/// Removes a file and persists the containing-directory change where supported.
fn remove_file(path: &Path) -> Result<(), PmRustError> {
    // `if let` instead of `.map_err(..)` avoids a per-instantiation closure
    // function the coverage gate counts separately.
    if let Err(source) = fs::remove_file(path) {
        return Err(PmRustError::Io {
            path: path.to_path_buf(),
            source,
        });
    }
    #[cfg(unix)]
    {
        sync_parent(path)
    }
    #[cfg(not(unix))]
    {
        Ok(())
    }
}

#[cfg(unix)]
/// Flushes the parent directory so a publication or deletion survives a crash.
fn sync_parent(path: &Path) -> Result<(), PmRustError> {
    #[cfg(test)]
    if tests::FAIL_PARENT_SYNC.with_borrow(|target| target.as_deref() == Some(path)) {
        return Err(PmRustError::Io {
            path: path.to_path_buf(),
            source: std::io::Error::other("injected parent directory sync failure"),
        });
    }
    // `let..else` instead of `.ok_or_else(..)` avoids a per-instantiation
    // closure function the coverage gate counts separately.
    let Some(parent) = path.parent() else {
        return Err(invalid("durable path has no parent directory"));
    };
    let directory = match File::open(parent) {
        Ok(directory) => directory,
        Err(source) => {
            return Err(PmRustError::Io {
                path: parent.to_path_buf(),
                source,
            });
        }
    };
    match directory.sync_all() {
        Ok(()) => {
            #[cfg(test)]
            tests::SYNCED_PARENTS.with_borrow_mut(|paths| paths.push(parent.to_path_buf()));
            Ok(())
        }
        Err(source) => Err(PmRustError::Io {
            path: parent.to_path_buf(),
            source,
        }),
    }
}

/// Encodes one validated item into canonical JavaScript-compatible TOON bytes.
pub(crate) fn canonical_item_bytes(document: &ItemDocument) -> Result<String, PmRustError> {
    // The validated shape contains only TOON-supported scalar and array values.
    let view = history::canonical_document_value(document);
    normalize_encoded_item(encode_default(&view))
}

/// Converts encoder failures into the public typed error before normalization.
fn normalize_encoded_item(encoded: Result<String, ToonError>) -> Result<String, PmRustError> {
    // `match` instead of `.map_err(..)` avoids a per-instantiation closure
    // function the coverage gate counts separately.
    let encoded = match encoded {
        Ok(encoded) => encoded,
        Err(error) => {
            return Err(PmRustError::ItemEncoding {
                reason: error.to_string(),
            });
        }
    };
    normalize_item_bytes(&encoded)
}

/// Normalizes Rust encoder output without changing ambiguous scalar semantics.
fn normalize_item_bytes(encoded: &str) -> Result<String, PmRustError> {
    let mut normalized = String::with_capacity(encoded.len() + 1);
    // Tabular rows follow their `{...}:` header. Preserve canonical scalar
    // quoting in those rows and in ordinary key/value fields.
    let mut inside_tabular_block = false;
    for line in encoded.lines() {
        if line.starts_with("tags[") {
            // The Rust encoder already quotes ambiguous array strings correctly.
            normalized.push_str(line);
        } else if inside_tabular_block && line.starts_with([' ', '\t']) {
            normalized.push_str(&normalize_row_bytes(line));
        } else if let Some((key, quoted)) = line.split_once(": \"") {
            let Some(value) = quoted.strip_suffix('"') else {
                return Err(PmRustError::ItemEncoding {
                    reason: "encoder emitted an unterminated quoted scalar".to_owned(),
                });
            };
            if safe_unquoted_scalar(value) {
                normalized.push_str(key);
                normalized.push_str(": ");
                normalized.push_str(value);
            } else {
                normalized.push_str(line);
            }
        } else {
            normalized.push_str(line);
        }
        normalized.push('\n');
        inside_tabular_block =
            line.contains('{') && line.contains('}') && line.trim_end().ends_with(':');
    }
    Ok(normalized)
}

/// Reports whether the JavaScript TOON encoder leaves this scalar unquoted.
///
/// Use the supported quoting API rather than probing the decoder: TOON v4.1
/// distinguishes numeric-looking strings such as `05` from numeric literals.
/// The decoder returns a string for `05`, but the encoder must keep its quotes.
/// Trailing-dot strings such as `0.` are unquoted in the published dialect.
fn safe_unquoted_scalar(value: &str) -> bool {
    !needs_quoting(value, ',')
}

/// Unquotes safe scalars in one tabular row while preserving every other field.
///
/// Fields keep their bytes unless they are a simple double-quoted segment with
/// no escapes whose content is safe to leave unquoted in the canonical dialect,
/// so ambiguous strings and timestamps stay exactly as the encoder wrote them.
fn normalize_row_bytes(line: &str) -> String {
    let indent_length = line.len() - line.trim_start().len();
    let (indent, rest) = line.split_at(indent_length);
    let mut normalized = String::with_capacity(line.len());
    normalized.push_str(indent);
    let mut field = String::new();
    let mut fields: Vec<String> = Vec::new();
    let mut inside_quotes = false;
    for character in rest.chars() {
        match character {
            '"' => {
                inside_quotes = !inside_quotes;
                field.push(character);
            }
            ',' if !inside_quotes => {
                fields.push(std::mem::take(&mut field));
            }
            _ => field.push(character),
        }
    }
    fields.push(field);
    for (index, entry) in fields.iter().enumerate() {
        if index > 0 {
            normalized.push(',');
        }
        let scalar = entry
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .filter(|value| !value.contains('"') && !value.contains('\\'));
        match scalar {
            Some(value) if safe_unquoted_scalar(value) => normalized.push_str(value),
            _ => normalized.push_str(entry),
        }
    }
    normalized
}

/// Reads UTF-8 state while treating an absent path as an expected empty value.
fn read_optional(path: &Path) -> Result<Option<String>, PmRustError> {
    match fs::read_to_string(path) {
        Ok(raw) => Ok(Some(raw)),
        Err(source) if source.kind() == ErrorKind::NotFound => Ok(None),
        Err(source) => Err(PmRustError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Refuses a replay image that the SDK cannot resolve at its journal target.
fn validate_recovery_item(path: &Path, bytes: &str, id: &str) -> Result<(), PmRustError> {
    crate::item::decode_item(path, bytes)
        .and_then(|document| crate::item::validate_file_identity(path, &document))
        .map_err(|_| PmRustError::RecoveryConflict {
            id: id.to_owned(),
            reason: "journal item identity does not match its target filename".to_owned(),
        })
}

/// Completes or clears an interrupted create whose durable journal still matches.
fn recover(pm_root: &Path, id: &str) -> Result<(), PmRustError> {
    let journal_path = pm_root
        .join("runtime/transactions")
        .join(format!("create-{id}.json"));
    let Some(raw) = read_optional(&journal_path)? else {
        return Ok(());
    };
    let journal: MutationJournal = match crate::strict_json::from_str(&raw) {
        Ok(value) => value,
        Err(error) => {
            return Err(PmRustError::RecoveryConflict {
                id: id.to_owned(),
                reason: format!("invalid durable journal: {error}"),
            });
        }
    };
    if journal.version != 1 || journal.id != id {
        return Err(PmRustError::RecoveryConflict {
            id: id.to_owned(),
            reason: "journal identity or version mismatch".to_owned(),
        });
    }
    let Some(folder) = type_folder(&journal.item_type) else {
        return Err(PmRustError::RecoveryConflict {
            id: id.to_owned(),
            reason: "journal contains an unsupported item type".to_owned(),
        });
    };
    let item_path = pm_root.join(folder).join(format!("{id}.toon"));
    let history_path = pm_root.join("history").join(format!("{id}.jsonl"));
    let item = read_optional(&item_path)?;
    let history = read_optional(&history_path)?;
    validate_recovery_item(&item_path, &journal.item_bytes, id)?;
    if item
        .as_ref()
        .is_some_and(|value| value != &journal.item_bytes)
        || history
            .as_ref()
            .is_some_and(|value| value != &journal.history_bytes)
    {
        return Err(PmRustError::RecoveryConflict {
            id: id.to_owned(),
            reason: "durable item or history bytes differ from the transaction journal".to_owned(),
        });
    }
    let repair = match (item.is_some(), history.is_some()) {
        (true, false) => atomic_write(&history_path, &journal.history_bytes),
        (false, true) => atomic_write(&item_path, &journal.item_bytes),
        (false, false) | (true, true) => Ok(()),
    };
    // `?` instead of `.and_then(..)` avoids a per-instantiation closure
    // function the coverage gate counts separately.
    repair?;
    remove_file(&journal_path)
}

/// Completes or clears an interrupted in-place mutation journal.
///
/// The journal records the exact intended post-mutation item bytes and history
/// line. Recovery restores a missing item half, recreates a wholly absent
/// history stream, and removes a transaction that already committed both
/// halves. Any other durable divergence refuses recovery instead of guessing.
fn recover_mutation(
    pm_root: &Path,
    operation: &str,
    id: &str,
) -> Result<(PathBuf, PathBuf), PmRustError> {
    let journal_path = pm_root
        .join("runtime/transactions")
        .join(format!("{operation}-{id}.json"));
    let Some(raw) = read_optional(&journal_path)? else {
        return locate_item(pm_root, id).map(|(item_path, _)| {
            (
                item_path,
                pm_root.join("history").join(format!("{id}.jsonl")),
            )
        });
    };
    let journal: MutationJournal = match crate::strict_json::from_str(&raw) {
        Ok(value) => value,
        Err(error) => {
            return Err(PmRustError::RecoveryConflict {
                id: id.to_owned(),
                reason: format!("invalid durable journal: {error}"),
            });
        }
    };
    if journal.version != 1 || journal.id != id {
        return Err(PmRustError::RecoveryConflict {
            id: id.to_owned(),
            reason: "journal identity or version mismatch".to_owned(),
        });
    }
    let Some(folder) = type_folder(&journal.item_type) else {
        return Err(PmRustError::RecoveryConflict {
            id: id.to_owned(),
            reason: "journal contains an unsupported item type".to_owned(),
        });
    };
    let item_relative = PathBuf::from(folder).join(format!("{id}.toon"));
    let history_relative = PathBuf::from("history").join(format!("{id}.jsonl"));
    let item_path = pm_root.join(&item_relative);
    let history_path = pm_root.join(&history_relative);
    let item = read_optional(&item_path)?;
    let history = read_history_bytes(&history_path)?;
    validate_recovery_item(&item_path, &journal.item_bytes, id)?;
    // The journal records both the pre-mutation item hash and the post-mutation
    // item bytes, so recovery can tell three crash states apart:
    //
    //   * the item already holds the post-mutation image (the item half
    //     committed, but the history append may not have) — complete the
    //     history half;
    //   * the item still holds the pre-mutation image (the crash happened
    //     before the item replace) — roll the whole transaction forward;
    //   * the item holds foreign bytes that match neither image — refuse.
    //
    // Without the pre-mutation hash, the second and third cases were
    // indistinguishable, and a crash between the item replace and the history
    // append blocked every later mutation on the identifier.
    let item_is_after = item.as_deref() == Some(journal.item_bytes.as_str());
    // `match` instead of `.ok().is_some_and(..)` keeps the before-image check
    // free of per-instantiation closure functions the coverage gate counts
    // separately.
    let item_is_before = match item.as_deref() {
        Some(bytes) => match crate::item::decode_item(&item_path, bytes) {
            Ok(document) => {
                crate::item::validate_file_identity(&item_path, &document).is_ok()
                    && history::document_hash(&OrderedDocument::from_document(&document))
                        == journal.before_item_hash
            }
            Err(_) => false,
        },
        None => false,
    };
    if !item_is_after && !item_is_before && item.is_some() {
        return Err(PmRustError::RecoveryConflict {
            id: id.to_owned(),
            reason: "durable item bytes match neither the pre-mutation nor post-mutation image"
                .to_owned(),
        });
    }
    // Judge the history before the item changes, so a refusal leaves both halves as they are.
    let missing = missing_history(pm_root, &history_path, id, &history, &journal.history_bytes)?;
    if !item_is_after {
        // The crash happened before the item replace, or the item half was
        // lost. Roll the whole transaction forward.
        atomic_replace(&item_path, &journal.item_bytes)?;
    }
    if !missing.is_empty() {
        append_history_line(&history_path, "", &missing)?;
    }
    remove_file(&journal_path)?;
    // Both exits must agree on shape. The no-journal exit above returns paths
    // already joined to `pm_root`, and every caller writes through what it gets
    // back, so returning the relative forms here would resolve against the
    // process working directory instead of the tracker.
    Ok((item_path, history_path))
}

/// Drains every journal for one item under the caller's item lock.
///
/// Native operation names contain underscores, never hyphens. Splitting at the
/// first hyphen therefore matches the full ID rather than an ambiguous suffix.
/// Sorting filenames makes multiple pending transactions deterministic; unknown
/// operation names retain the same in-place journal format and recovery rules.
fn recover_pending_journals(pm_root: &Path, id: &str) -> Result<(), PmRustError> {
    let transactions = pm_root.join("runtime/transactions");
    let entries = match crate::workspace::read_directory(&transactions) {
        Ok(entries) => entries,
        Err(PmRustError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let mut names: Vec<_> = entries.iter().map(fs::DirEntry::file_name).collect();
    names.sort();
    let target = format!("{id}.json");
    for name in names {
        let name = name.to_string_lossy();
        let Some((operation, item_filename)) = name.split_once('-') else {
            continue;
        };
        if item_filename != target {
            continue;
        }
        let recovery = if operation == "create" {
            recover(pm_root, id)
        } else {
            recover_mutation(pm_root, operation, id).map(|_| ())
        };
        match recovery {
            Ok(()) => {}
            Err(PmRustError::RecoveryConflict { id, reason }) => {
                return Err(PmRustError::RecoveryConflict {
                    id,
                    reason: format!(
                        "journal runtime/transactions/{name}: {reason}; reconcile this journal with the item and history, then retry"
                    ),
                });
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Replays any durable journal and reads the locked document for an in-place
/// mutation. Reading the stored document only after recovery and under the
/// caller's lock guarantees no writer ever applies changes to stale bytes.
fn recover_and_locate(
    pm_root: &Path,
    operation: &str,
    id: &str,
) -> Result<(PathBuf, PathBuf, ItemDocument), PmRustError> {
    recover_pending_journals(pm_root, id)?;
    recover_mutation(pm_root, operation, id).and_then(|(item_path, history_path)| {
        locate_item(pm_root, id)
            .map(|(_item_path, before_document)| (item_path, history_path, before_document))
    })
}

/// Fences recovery writes against lease replacement, then releases the gate for validation.
fn recover_fenced_item(
    pm_root: &Path,
    operation: &str,
    id: &str,
    lock: &ItemLock,
    ttl: u64,
) -> Result<(PathBuf, PathBuf, ItemDocument), PmRustError> {
    #[cfg(test)]
    tests::before_fenced_recovery();
    let _gate = fence_item(pm_root, id, lock, ttl)?;
    recover_and_locate(pm_root, operation, id)
}

/// Locates the single stored document for one stable identifier.
///
/// The traversal mirrors `Workspace::read_items`: it walks every directory
/// that `outside_items` admits and recurses into subdirectories, so
/// an item stored at `tasks/<subdir>/<id>.toon` or in a non-canonical type
/// folder is found by `update`, `comment`, and `close` exactly as `get` finds
/// it. The previous hardcoded 11-folder top-level probe missed those items.
fn locate_item(pm_root: &Path, id: &str) -> Result<(PathBuf, ItemDocument), PmRustError> {
    let mut found: Vec<(PathBuf, ItemDocument)> = Vec::new();
    locate_item_recursive(pm_root, true, id, &mut found)?;
    match found.len() {
        0 => Err(PmRustError::ItemNotFound { id: id.to_owned() }),
        1 => Ok(found.remove(0)),
        _ => Err(PmRustError::DuplicateItemId {
            id: id.to_owned(),
            first: found[0].0.clone(),
            second: found[1].0.clone(),
        }),
    }
}

/// Recursively collects every `<id>.toon` file under `dir`.
///
/// `at_root` is `true` only for the immediate `pm_root`, where the
/// non-item directories (`history`, `runtime`, …) are skipped, matching
/// `Workspace::read_items`. Deeper levels recurse into every directory but
/// `.agents` and `.git`, as `collect_toon_paths` does, so nested item folders resolve.
fn locate_item_recursive(
    dir: &Path,
    at_root: bool,
    id: &str,
    found: &mut Vec<(PathBuf, ItemDocument)>,
) -> Result<(), PmRustError> {
    // `read_directory` and `read_optional` map IO failures with `match`, not
    // closures, so they do not spawn per-instantiation closure functions the
    // coverage gate would count as uncovered when the IO always succeeds.
    locate_item_entries(crate::workspace::read_directory(dir)?, at_root, id, found)
}

/// Probes a real directory snapshot, skipping entries removed before metadata reads.
fn locate_item_entries(
    entries: Vec<fs::DirEntry>,
    at_root: bool,
    id: &str,
    found: &mut Vec<(PathBuf, ItemDocument)>,
) -> Result<(), PmRustError> {
    let target = format!("{id}.toon");
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        // The listing already knows these are unrelated regular files. Keep
        // live metadata checks for targets, directories, symlinks and unknown
        // types, including a target moved after this directory snapshot.
        if name != target && entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        locate_item_entry(&entry, at_root, id, &target, found)?;
    }
    Ok(())
}

/// Applies the original live checks to a possible target or traversable entry.
fn locate_item_entry(
    entry: &fs::DirEntry,
    at_root: bool,
    id: &str,
    target: &str,
    found: &mut Vec<(PathBuf, ItemDocument)>,
) -> Result<(), PmRustError> {
    #[cfg(test)]
    tests::LOCATOR_METADATA_ENTRIES.with(|count| count.set(count.get() + 1));
    let entry_path = entry.path();
    if entry_path.is_symlink() {
        return Ok(());
    }
    let name = entry.file_name().to_string_lossy().into_owned();
    if crate::workspace::outside_items(name.as_ref(), at_root) {
        return Ok(());
    }
    if entry_path.is_dir() {
        locate_item_recursive(&entry_path, false, id, found)?;
    } else if entry_path.is_file() && name == target {
        // A matching item that vanishes after metadata remains a typed I/O
        // failure. Mutators still call this locator under their item lock.
        let raw = match fs::read_to_string(&entry_path) {
            Ok(raw) => raw,
            Err(source) => {
                return Err(PmRustError::Io {
                    path: entry_path.clone(),
                    source,
                });
            }
        };
        let document = crate::item::decode_item(&entry_path, &raw)?;
        // Preserve ownership's missing-index contract for an unresolvable alias.
        crate::item::validate_file_identity(&entry_path, &document)
            .map_err(|_| PmRustError::ItemNotFound { id: id.to_owned() })?;
        found.push((entry_path, document));
    }
    Ok(())
}

/// Validates shared mutation inputs common to every in-place transaction.
fn validate_mutation_request(author: &str, timestamp: Option<&str>) -> Result<String, PmRustError> {
    if author.trim().is_empty() {
        return Err(invalid_mutation("author must not be empty"));
    }
    crate::AuthorIdentity::validate_credentials(author, "--author")?;
    match timestamp {
        // Caller-supplied timestamps must be validated in full. A malformed
        // timestamp on an in-place mutation must report the mutation variant,
        // not the create variant, so the failure reads as `invalid mutation
        // request` rather than `invalid create request`.
        Some(value) => {
            // A malformed timestamp on an in-place mutation reports the
            // mutation variant, not the create variant, so the failure reads
            // as `invalid mutation request` rather than `invalid create
            // request`. `match` avoids a per-instantiation `map_err` closure.
            if validate_timestamp(value).is_err() {
                return Err(invalid_mutation(
                    "timestamp must be a non-empty UTC RFC 3339 value",
                ));
            }
            Ok(value.to_owned())
        }
        // `now_iso` emits canonical UTC RFC 3339 by construction, so the
        // generated value needs no second validation pass.
        None => Ok(now_iso()),
    }
}

/// Prepares exactly the create document used by apply, without acquiring a lock.
fn prepare_create_document(
    request: &mut CreateItem,
    settings: &MutationSettings,
    lifecycle: &crate::list_registry::Lifecycle,
) -> Result<(&'static str, String, ItemDocument), PmRustError> {
    let folder = validate_request(request, settings)?;
    validate_scalar_closure(
        settings,
        lifecycle,
        &request.status,
        request.message.as_deref(),
    )?;
    crate::collation::normalize_tags(&mut request.tags);
    // `match` instead of `.unwrap_or_else(now_iso)` avoids a per-instantiation
    // closure function the coverage gate counts separately.
    let timestamp = match request.timestamp.clone() {
        Some(value) => value,
        None => now_iso(),
    };
    validate_timestamp(&timestamp)?;
    let mut extra = Map::new();
    extra.insert("author".to_owned(), Value::String(request.author.clone()));
    let document = ItemDocument {
        metadata: ItemMetadata {
            id: request.id.clone(),
            title: request.title.clone(),
            description: request.description.clone(),
            item_type: request.item_type.clone(),
            status: request.status.clone(),
            priority: request.priority,
            tags: request.tags.clone(),
            created_at: timestamp.clone(),
            updated_at: timestamp.clone(),
            parent: None,
            extra,
        },
        body: request.body.clone(),
    };
    Ok((folder, timestamp, document))
}

/// Enforces ownership on scalar writes and previews using the persisted principal.
///
/// Callers resolve `caller_principal`: native apply uses the scoped session identity,
/// while previews use only the batch author, so no ambient identity is inherited.
fn validate_scalar_owner(
    settings: &MutationSettings,
    before: &ItemDocument,
    caller_principal: &str,
) -> Result<(), PmRustError> {
    let owner = ownership_text(before, "assignee");
    let held = ownership_text(before, "claim_principal");
    let principal = if held.trim().is_empty() {
        owner.trim()
    } else {
        held.trim()
    };
    if !owner.trim().is_empty()
        && principal != caller_principal
        && settings.governance.policy() == "strict"
    {
        return Err(owner_conflict(
            Some(&owner),
            format!(
                "Item {} is assigned to {}. Use the owning principal or the published SDK with an intentional force override.",
                before.metadata.id,
                crate::AuthorIdentity::redact_credentials(owner.trim())
            ),
            serde_json::json!({"code":"ownership_conflict","required":"Use the owning principal or the published SDK with an intentional force override."}),
        ));
    }
    Ok(())
}

/// Closure requirements follow the configured close target, independently of roles.
fn validate_scalar_closure(
    settings: &MutationSettings,
    lifecycle: &crate::list_registry::Lifecycle,
    status: &str,
    reason: Option<&str>,
) -> Result<(), PmRustError> {
    if lifecycle.closes(status)
        && settings.governance.require_close_reason.unwrap_or(true)
        && reason.is_none_or(|text| text.trim().is_empty())
    {
        return Err(close_refusal(
            "A configured close status requires an author-controlled closing reason.".to_owned(),
            2,
            serde_json::json!({"code":"close_reason_required","required":"Use the close API with an explicit closing summary, or supply a mutation message."}),
        ));
    }
    Ok(())
}

/// Uses apply's settings validation and normalization for a non-writing create.
pub(crate) fn prepare_create_preview(
    settings_bytes: &[u8],
    lifecycle: &crate::list_registry::Lifecycle,
    mut request: CreateItem,
) -> Result<ItemDocument, PmRustError> {
    let settings = decode_mutation_settings(settings_bytes)?;
    let (_, _, document) = prepare_create_document(&mut request, &settings, lifecycle)?;
    canonical_item_bytes(&document).map(|_| document)
}

/// Executes one validated, locked, journaled, no-overwrite create transaction.
pub(crate) fn create_item(
    pm_root: &Path,
    mut request: CreateItem,
) -> Result<CreateResult, PmRustError> {
    let settings = read_settings(pm_root)?;
    let lifecycle = crate::list_registry::Lifecycle::load(pm_root)?;
    let (folder, timestamp, document) =
        prepare_create_document(&mut request, &settings, &lifecycle)?;
    let _lock = acquire_lock(
        pm_root,
        &request.id,
        &request.author,
        &settings,
        request.force_stale_lock,
        lock_wait_budget(
            std::env::var("PM_LOCK_WAIT_MS").ok().as_deref(),
            settings.locks.wait_ms,
        ),
    )?;
    recover_pending_journals(pm_root, &request.id)?;
    let item_relative = PathBuf::from(folder).join(format!("{}.toon", request.id));
    let history_relative = PathBuf::from("history").join(format!("{}.jsonl", request.id));
    let item_path = pm_root.join(&item_relative);
    let history_path = pm_root.join(&history_relative);
    if item_path.exists() || history_path.exists() {
        return Err(PmRustError::ItemAlreadyExists { id: request.id });
    }
    canonical_item_bytes(&document).and_then(|item_bytes| {
        let ordered = OrderedDocument::from_document(&document);
        let after_hash = history::document_hash(&ordered);
        let patch = history::history_patch(
            &OrderedDocument {
                metadata: Vec::new(),
                body: String::new(),
            },
            &ordered,
        );
        let entry = history::history_entry(
            &timestamp,
            &request.author,
            "create",
            request.provenance_role.as_deref(),
            patch,
            EMPTY_DOCUMENT_HASH.to_owned(),
            after_hash.clone(),
            Some(request.message.as_deref().unwrap_or_default()),
        );
        let history_bytes = history::history_line(&entry);
        let journal = MutationJournal {
            version: 1,
            id: request.id.clone(),
            item_type: request.item_type,
            item_bytes: item_bytes.clone(),
            history_bytes: history_bytes.clone(),
            // A create has no pre-mutation item, so the before-image hash is
            // the empty document hash. The create recovery path treats a
            // missing item as a discardable transaction and never consults
            // this field, but the journal shape is shared with in-place
            // mutations and must stay serializable.
            before_item_hash: EMPTY_DOCUMENT_HASH.to_owned(),
        };
        let journal_path = pm_root
            .join("runtime/transactions")
            .join(format!("create-{}.json", request.id));
        let journal_bytes = format!(
            "{}\n",
            // This concrete structure has no fallible custom serializers.
            serde_json::to_string_pretty(&journal).unwrap_or_default()
        );
        let result = CreateResult {
            item: document,
            item_path: item_relative,
            history_path: history_relative,
            after_hash,
        };
        atomic_write(&journal_path, &journal_bytes)
            .and_then(|()| atomic_write(&item_path, &item_bytes))
            .and_then(|()| atomic_write(&history_path, &history_bytes))
            .and_then(|()| remove_file(&journal_path))
            .map(|()| result)
    })
}

/// An update as it will be stored, with what its receipt reports beside it.
struct PreparedUpdate {
    document: ItemDocument,
    /// Evidence options that named no text where the item had none. The published receipt counts them.
    blanks: usize,
    warnings: Vec<String>,
    released_claim: Option<Value>,
}

/// Whether an update names a field to store, apart from the status.
fn names_fields(request: &UpdateItem, options: &UpdateOptions) -> bool {
    options.resolution.is_some()
        || options.expected_result.is_some()
        || options.actual_result.is_some()
        || request.title.is_some()
        || request.description.is_some()
        || request.priority.is_some()
        || request.tags.is_some()
        || request.body.is_some()
}

/// Gives a status the id that is stored for it, and refuses a name that no status has.
fn resolve_status(
    request: &mut UpdateItem,
    lifecycle: &crate::list_registry::Lifecycle,
) -> Result<(), PmRustError> {
    let Some(status) = &mut request.status else {
        return Ok(());
    };
    if lifecycle.known(status) {
        *status = lifecycle.canonical(status);
        return Ok(());
    }
    let allowed = lifecycle.statuses();
    Err(crate::collections::refusal(
        format!(
            "Invalid status value \"{status}\". Allowed: {}",
            allowed.join(", ")
        ),
        2,
        serde_json::json!({
            "code": "invalid_argument_value",
            "title": "Invalid argument value",
            "required": "Use values that match documented command constraints.",
            "flag": "--status",
            "value": status,
            "recovery": {"allowed_values": allowed},
            "next_steps": [
                format!("Allowed values: {}", allowed.join("|")),
                "Run \"pm update --help\" to confirm command-specific constraints.",
            ],
            "examples": ["pm update --help"],
        }),
    ))
}

/// Refuses values that no stored item may hold, and an update without any value.
fn validate_update(request: &mut UpdateItem, options: &UpdateOptions) -> Result<(), PmRustError> {
    if let Some(tags) = &mut request.tags {
        crate::collation::normalize_tags(tags);
    }
    if [&request.title, &request.status]
        .into_iter()
        .flatten()
        .any(|value| value.trim().is_empty())
    {
        return Err(invalid_mutation("title and status must not be empty"));
    }
    if request.priority.is_some_and(|value| value > 4) {
        return Err(invalid_mutation("priority must be between 0 and 4"));
    }
    if request.status.is_none() && !names_fields(request, options) {
        return Err(invalid_mutation(
            "an update must provide at least one field to change",
        ));
    }
    Ok(())
}

/// Stores the named fields except the status and names those that differ from `before`. An
/// evidence option without text removes the field; the published receipt counts it also
/// where the item had none.
fn apply_update_fields(
    document: &mut ItemDocument,
    before: &ItemDocument,
    request: &UpdateItem,
    options: &UpdateOptions,
) -> Vec<&'static str> {
    let mut changed = Vec::new();
    for (field, value) in [
        ("resolution", &options.resolution),
        ("expected_result", &options.expected_result),
        ("actual_result", &options.actual_result),
    ] {
        let Some(value) = value.as_deref().map(crate::orientation::trim_control) else {
            continue;
        };
        if value.is_empty() {
            document.metadata.extra.remove(field);
        } else {
            document
                .metadata
                .extra
                .insert(field.to_owned(), value.into());
        }
        if before.metadata.extra.get(field).and_then(Value::as_str) != Some(value) {
            changed.push(field);
        }
    }
    let (stored, held) = (&mut document.metadata, &before.metadata);
    if let Some(title) = request.title.clone() {
        stored.title = title;
    }
    if let Some(description) = request.description.clone() {
        stored.description = description;
    }
    if let Some(priority) = request.priority {
        stored.priority = priority;
    }
    if let Some(tags) = request.tags.clone() {
        stored.tags = tags;
    }
    if let Some(body) = request.body.clone() {
        document.body = body;
    }
    let stored = &document.metadata;
    changed.extend(
        [
            ("title", stored.title != held.title),
            ("description", stored.description != held.description),
            ("priority", stored.priority != held.priority),
            ("tags", stored.tags != held.tags),
            ("body", document.body != before.body),
        ]
        .into_iter()
        .filter(|(_, differs)| *differs)
        .map(|(field, _)| field),
    );
    changed
}

/// Applies an update that does not close the item. `earlier` is what an ended item held in
/// its last active state, for an update that returns it to active work.
#[allow(clippy::too_many_arguments)]
fn prepare_update_document(
    before_document: &ItemDocument,
    request: &UpdateItem,
    options: &UpdateOptions,
    caller_principal: &str,
    timestamp: &str,
    lifecycle: &crate::list_registry::Lifecycle,
    earlier: Option<ended_state::StateBeforeEnd>,
) -> PreparedUpdate {
    let mut document = before_document.clone();
    let from = before_document.metadata.status.as_str();
    let mut returned = None;
    if let Some(status) = &request.status {
        document.metadata.status.clone_from(status);
        if lifecycle.terminal(from) && !lifecycle.terminal(status) {
            returned = Some(ended_state::return_to_work(&mut document, earlier));
        }
        ended_state::settle_completion(&mut document, from, lifecycle, timestamp);
    }
    // A value the same update names wins over what the history brings back.
    let blanks = apply_update_fields(&mut document, before_document, request, options)
        .into_iter()
        .filter(|field| ["resolution", "expected_result", "actual_result"].contains(field))
        .filter(|field| {
            !before_document.metadata.extra.contains_key(*field)
                && !document.metadata.extra.contains_key(*field)
        })
        .count();
    let mut warnings = Vec::new();
    let mut released_claim = None;
    if lifecycle.cancels(&document.metadata.status) {
        released_claim = released_claim_by_other(before_document, caller_principal);
        if let Some(released) = &released_claim {
            warnings.push(claim_released_warning(&document.metadata.id, released));
        }
        for field in ["claim_principal", "assignee"] {
            document.metadata.extra.remove(field);
        }
    }
    if let Some(returned) = returned {
        warnings.extend(returned.report(&document).warnings);
    }
    timestamp.clone_into(&mut document.metadata.updated_at);
    PreparedUpdate {
        document,
        blanks,
        warnings,
        released_claim,
    }
}

/// Uses apply's author, clock, normalization and document encoder without writes.
pub(crate) fn prepare_update_preview(
    settings_bytes: &[u8],
    lifecycle: &crate::list_registry::Lifecycle,
    before: &ItemDocument,
    mut request: UpdateItem,
) -> Result<ItemDocument, PmRustError> {
    let timestamp = validate_mutation_request(&request.author, request.timestamp.as_deref())?;
    let settings = decode_mutation_settings(settings_bytes)?;
    // Previews never inherit an ambient session: the batch author is the caller.
    let principal = request.author.trim().to_owned();
    let options = UpdateOptions::default();
    validate_scalar_owner(&settings, before, &principal)?;
    if let Some(status) = &request.status {
        validate_scalar_closure(&settings, lifecycle, status, request.message.as_deref())?;
    }
    validate_update(&mut request, &options)?;
    // Admission refuses a status change of an ended item, so no earlier state comes back here.
    let document = prepare_update_document(
        before, &request, &options, &principal, &timestamp, lifecycle, None,
    )
    .document;
    canonical_item_bytes(&document).map(|_| document)
}

/// Applies evidence and ordinary fields in the same locked update.
pub(crate) fn update_item_with_options(
    pm_root: &Path,
    display_root: &Path,
    request: UpdateItem,
    options: &UpdateOptions,
) -> Result<MutationResult, PmRustError> {
    let settings = read_settings(pm_root)?;
    let expected = options
        .expect_hash
        .as_deref()
        .map(|raw| revision::parse(&request.id, raw, &settings.id_prefix))
        .transpose()?;
    let timestamp = validate_mutation_request(&request.author, request.timestamp.as_deref())?;
    let lock = acquire_lock(
        pm_root,
        &request.id,
        &request.author,
        &settings,
        request.force_stale_lock,
        lock_wait_budget(
            std::env::var("PM_LOCK_WAIT_MS").ok().as_deref(),
            settings.locks.wait_ms,
        ),
    )?;
    // A stale caller must not even replay an outstanding journal. Recovery
    // can advance the document, so also check the actual update before-image.
    if let Some(hash) = &expected {
        revision::check(
            pm_root,
            &locate_item(pm_root, &request.id)?.1,
            hash,
            revision::Phase::BeforeRecovery,
        )?;
    }
    let (item_path, history_path, before_document) = recover_fenced_item(
        pm_root,
        "update",
        &request.id,
        &lock,
        settings.locks.ttl_seconds,
    )?;
    #[cfg(test)]
    tests::after_item_read();
    if let Some(hash) = &expected {
        revision::check(
            pm_root,
            &before_document,
            hash,
            revision::Phase::AfterRecovery,
        )?;
    }
    // The stored document must be read under the lock so no writer ever
    // applies changes to stale bytes.
    let locked = LockedItem {
        lock: &lock,
        item_path: &item_path,
        history_path: &history_path,
        before: &before_document,
    };
    update_locked(
        pm_root,
        display_root,
        request,
        options,
        &settings,
        timestamp,
        &locked,
    )
}

/// Applies an update to the item that its lock protects, or closes the item with it.
fn update_locked(
    pm_root: &Path,
    display_root: &Path,
    mut request: UpdateItem,
    options: &UpdateOptions,
    settings: &MutationSettings,
    timestamp: String,
    locked: &LockedItem<'_>,
) -> Result<MutationResult, PmRustError> {
    let before = locked.before;
    let lifecycle = crate::list_registry::Lifecycle::load(pm_root)?;
    let principal = crate::ownership::caller_principal(&request.author);
    let from = before.metadata.status.as_str();
    // GH-1628: naming the close status of a closed item again is no second closure.
    let repeats = request
        .status
        .take_if(|status| lifecycle.closes(status) && lifecycle.closes(from))
        .is_some();
    if repeats && !names_fields(&request, options) {
        return Ok(unchanged_result(pm_root, locked));
    }
    validate_scalar_owner(settings, before, &principal)?;
    resolve_status(&mut request, &lifecycle)?;
    validate_update(&mut request, options)?;
    if request
        .status
        .as_deref()
        .is_some_and(|status| lifecycle.closes(status))
    {
        let closing = closing_request(&request, options);
        let plan = plan_close(pm_root, display_root, &closing, timestamp, true)?;
        let edits = Some((&request, options));
        return close_locked(
            pm_root,
            display_root,
            &closing,
            settings,
            plan,
            edits,
            locked,
        );
    }
    let returns = lifecycle.terminal(from)
        && request
            .status
            .as_deref()
            .is_some_and(|status| !lifecycle.terminal(status));
    let earlier = if returns {
        let history = crate::orientation::records_at(pm_root, &request.id)?;
        ended_state::before_end(&history, &lifecycle)
    } else {
        None
    };
    let mut prepared = prepare_update_document(
        before, &request, options, &principal, &timestamp, &lifecycle, earlier,
    );
    if repeats {
        prepared.warnings.push(TERMINAL_STATE_UNCHANGED.to_owned());
    }
    let _gate = fence_item(
        pm_root,
        &request.id,
        locked.lock,
        settings.locks.ttl_seconds,
    )?;
    let mut result = commit_mutation(
        pm_root,
        "update",
        before,
        prepared.document,
        &timestamp,
        &request.author,
        request.provenance_role.as_deref(),
        request.message.as_deref(),
        locked.item_path,
        locked.history_path,
    )?;
    result.update_changed_field_count += prepared.blanks;
    result.warnings = ownership_warning(settings, before, &principal)
        .into_iter()
        .chain(prepared.warnings)
        .collect();
    result.released_claim = prepared.released_claim;
    Ok(result)
}

/// Reports an update that repeats the closed state an item already has.
const TERMINAL_STATE_UNCHANGED: &str = "terminal_state_unchanged";

/// The locked item a writer judges, with the files it is stored in.
struct LockedItem<'a> {
    lock: &'a ItemLock,
    item_path: &'a Path,
    history_path: &'a Path,
    before: &'a ItemDocument,
}

/// The receipt of an update that found nothing to write.
fn unchanged_result(pm_root: &Path, locked: &LockedItem<'_>) -> MutationResult {
    MutationResult {
        update_changed_field_count: 0,
        close_receipt: None,
        close_changed_fields: Vec::new(),
        warnings: vec![TERMINAL_STATE_UNCHANGED.to_owned()],
        released_claim: None,
        item: locked.before.clone(),
        item_path: relative_to_tracker(pm_root, locked.item_path),
        history_path: relative_to_tracker(pm_root, locked.history_path),
        after_hash: history::document_hash(&OrderedDocument::from_document(locked.before)),
    }
}

/// The closure that an update to the close status asks for. Its message is the reason.
fn closing_request(request: &UpdateItem, options: &UpdateOptions) -> CloseItem {
    CloseItem {
        id: request.id.clone(),
        reason: request.message.clone().unwrap_or_default(),
        author: request.author.clone(),
        timestamp: request.timestamp.clone(),
        provenance_role: request.provenance_role.clone(),
        force_stale_lock: request.force_stale_lock,
        fields: CloseFields {
            message: request.message.clone(),
            author_resolved: options.author_resolved,
            ..CloseFields::default()
        },
    }
}

/// Warns about a write to the item of another holder where the tracker only warns.
fn ownership_warning(
    settings: &MutationSettings,
    before: &ItemDocument,
    caller_principal: &str,
) -> Option<String> {
    let owner = ownership_text(before, "assignee");
    let held = ownership_text(before, "claim_principal");
    let principal = if held.trim().is_empty() {
        owner.trim()
    } else {
        held.trim()
    };
    (!owner.trim().is_empty()
        && principal != caller_principal
        && settings.governance.policy() == "warn")
        .then(|| {
            format!(
                "ownership_warning:assignee_conflict:{}:{}",
                before.metadata.id,
                crate::AuthorIdentity::redact_credentials(owner.trim())
            )
        })
}

/// Names the claim of another principal that the end of an item clears.
fn claim_released_warning(id: &str, released: &Value) -> String {
    format!(
        "claim_released:{id}:{}",
        released["previous_assignee"].as_str().unwrap_or_default()
    )
}

/// Appends one comment row to an existing item's comment list.
pub(crate) fn comment_item(
    pm_root: &Path,
    request: &CommentItem,
) -> Result<MutationResult, PmRustError> {
    let settings = read_settings(pm_root)?;
    let timestamp = validate_mutation_request(&request.author, request.timestamp.as_deref())?;
    if request.text.trim().is_empty() {
        return Err(invalid_mutation("comment text must not be empty"));
    }
    let lock = acquire_lock(
        pm_root,
        &request.id,
        &request.author,
        &settings,
        request.force_stale_lock,
        lock_wait_budget(
            std::env::var("PM_LOCK_WAIT_MS").ok().as_deref(),
            settings.locks.wait_ms,
        ),
    )?;
    let (item_path, history_path, before_document) = recover_fenced_item(
        pm_root,
        "comment",
        &request.id,
        &lock,
        settings.locks.ttl_seconds,
    )?;
    #[cfg(test)]
    tests::after_item_read();
    validate_scalar_owner(
        &settings,
        &before_document,
        &crate::ownership::caller_principal(&request.author),
    )?;
    let mut document = before_document.clone();
    let row = serde_json::json!({
        "created_at": timestamp,
        "author": request.author,
        "text": request.text,
    });
    let mut comments = match document.metadata.extra.get("comments") {
        None => Vec::new(),
        Some(Value::Array(values)) => values.clone(),
        // A scalar, object, or null `comments` value is not a compatible
        // append target. Silently substituting an empty array would destroy
        // the stored content durably, so refuse the mutation instead.
        Some(_) => {
            return Err(invalid_mutation("existing comments value is not an array"));
        }
    };
    comments.push(row);
    crate::collation::normalize_comments(&mut comments);
    document
        .metadata
        .extra
        .insert("comments".to_owned(), Value::Array(comments));
    document.metadata.updated_at.clone_from(&timestamp);
    let _gate = fence_item(pm_root, &request.id, &lock, settings.locks.ttl_seconds)?;
    commit_mutation(
        pm_root,
        "comment",
        &before_document,
        document,
        &timestamp,
        &request.author,
        request.provenance_role.as_deref(),
        request.message.as_deref(),
        &item_path,
        &history_path,
    )
}

/// Creates a published usage or conflict refusal for closure metadata.
fn close_refusal(detail: String, exit_code: u8, context: Value) -> PmRustError {
    let context = if exit_code == 2 && detail.starts_with("Invalid ") {
        let mut guidance = serde_json::json!({"code":"invalid_argument_value","title":"Invalid argument value","required":"Use values that match documented command constraints.","next_steps":["Check allowed values in command help, then rerun with corrected input."],"examples":["pm close --help","pm contracts --command <command> --flags-only --json"]});
        if let Some(field) = context["field"].as_str() {
            guidance["flag"] = serde_json::json!(format!("--{field}"));
            guidance["value"] = context["value"].clone();
        }
        guidance
    } else {
        context
    };
    crate::collections::refusal(detail, exit_code, context)
}

/// Resolves explicit evidence validation, including the oracle's disabled aliases.
fn close_mode(raw: Option<&str>, settings: &Value) -> Result<String, PmRustError> {
    let Some(raw) = raw else {
        let governance = &settings["governance"];
        return Ok(match governance["preset"].as_str() {
            Some("strict") => "strict",
            Some("default") => "warn",
            Some("custom") => governance["close_validation_default"]
                .as_str()
                .unwrap_or("warn"),
            _ => "off",
        }
        .to_owned());
    };
    match raw.trim().to_lowercase().as_str() {
        "" | "warn" => Ok("warn".to_owned()),
        "off" | "none" | "disabled" => Ok("off".to_owned()),
        "strict" => Ok("strict".to_owned()),
        _ => Err(close_refusal(
            format!(
                "Invalid --validate-close mode \"{raw}\" (expected \"off\", \"warn\", or \"strict\")"
            ),
            2,
            serde_json::json!({}),
        )),
    }
}

/// Finds missing nonblank closure evidence in canonical field order.
fn missing_close_fields(document: &ItemDocument) -> Vec<&'static str> {
    ["resolution", "expected_result", "actual_result"]
        .into_iter()
        .filter(|key| ownership_text(document, key).trim().is_empty())
        .collect()
}

/// Formats the published strict refusal when one or more children are open.
fn active_children_refusal(
    display_root: &Path,
    request: &CloseItem,
    children: &[String],
    failed_tests: bool,
    routed: bool,
) -> PmRustError {
    let id = &request.id;
    let mut next_steps = vec![
        "Close each finished one with its own evidence (pm close), cancel one that is no longer needed, or give one that belongs elsewhere another parent (pm update --parent).".to_owned(),
    ];
    let mut recovery = serde_json::json!({});
    if let Some(scope) = crate::refusal::mutation_recovery_scope(display_root) {
        let mut list = scope.clone();
        list.extend(
            [
                "list",
                "--parent",
                id,
                "--fields",
                "id,title,status,assignee",
            ]
            .map(str::to_owned),
        );
        if let Some(command) = crate::replay_command("pm", &list) {
            next_steps.insert(
                0,
                format!("See the open children and who holds them with {command}"),
            );
            recovery["next_best_command"] = command.into();
        }
        if failed_tests {
            next_steps.push("Where they may stay open, settle the linked tests first: they failed when they last ran, and --validate-close warn would pass over that as well.".to_owned());
        } else if routed {
            // No single command stores the other edits of an update and closes over open children.
            next_steps.push("Where they may stay open, store the other fields with an update of their own, then close with pm close, --validate-close warn and the reason why.".to_owned());
        } else if let Some(retry) =
            warn_close_command(scope, request, "<why the children may stay open>", None)
        {
            next_steps.push(format!(
                "Where they may stay open, close with the reason why: {retry}"
            ));
        }
    }
    close_refusal(
        format!(
            "Cannot close item {id}: active child items remain open ({}).",
            children.join(", ")
        ),
        2,
        serde_json::json!({
            "code": "close_validation_active_children",
            "required": format!("Close, cancel or move the open children of {id}, then repeat the same {}.", if routed { "update" } else { "close" }),
            "why": "The item would say that its work is done while a part of it is still open.",
            "recovery": recovery,
            "next_steps": next_steps,
        }),
    )
}

/// Refuses a closing update without the evidence that the tracker requires.
fn routed_evidence_refusal(id: &str, missing: &[&str], labels: &[String]) -> PmRustError {
    let flags: Vec<String> = missing
        .iter()
        .map(|key| format!("--{}", key.replace('_', "-")))
        .collect();
    let required = format!(
        "No changes were made. Repeat the same update so that it stores a value for {}, and drop any unset or schema field input that clears one.",
        flags.join(", ")
    );
    close_refusal(
        format!(
            "Cannot close item {id}: missing {}. {required}",
            labels.join(", ")
        ),
        2,
        serde_json::json!({
            "code": "close_validation_missing_fields",
            "required": required,
            "recovery": {"missing": flags},
            "next_steps": [required],
        }),
    )
}

/// Options that make a suggested write run as the identity the caller named, with its ownership override.
fn caller_identity_args(request: &CloseItem) -> Vec<String> {
    let mut args = Vec::new();
    if !request.fields.author_resolved {
        args.push(format!("--author={}", request.author));
    }
    if request.fields.force {
        args.push("--force".to_owned());
    }
    args
}

/// Replays supplied close options with a caller-provided exception reason.
fn warn_close_command(
    mut args: Vec<String>,
    request: &CloseItem,
    reason: &str,
    revision: Option<&str>,
) -> Option<String> {
    let fields = &request.fields;
    args.extend(["close", &request.id, reason].map(str::to_owned));
    for (flag, value) in [
        ("--duplicate-of", fields.duplicate_of.as_deref()),
        ("--resolution", fields.resolution.as_deref()),
        ("--expected-result", fields.expected_result.as_deref()),
        ("--actual-result", fields.actual_result.as_deref()),
        ("--completed-at", fields.completed_at.as_deref()),
        ("--message", fields.message.as_deref()),
    ] {
        if let Some(value) = value.filter(|value| !value.trim().is_empty()) {
            args.push(format!("{flag}={value}"));
        }
    }
    args.extend(caller_identity_args(request));
    args.extend(revision.map(|hash| format!("--expect-hash={}={hash}", request.id)));
    args.extend(["--validate-close", "warn"].map(str::to_owned));
    crate::replay_command("pm", &args)
}

/// Counts all outcomes in one recorded linked-test run.
fn test_run_counts(run: &Value) -> (u64, u64, u64) {
    let count = |key| run[key].as_u64().unwrap_or_default();
    (count("passed"), count("failed"), count("skipped"))
}

/// Whether a stored run accounts for a currently linked command.
fn test_run_covers(run: &Value, command: &str, matching: usize, path_only: usize) -> bool {
    let executions = run["executions"].as_array();
    let logged = executions.map_or(0, Vec::len);
    let matching_executions = executions
        .into_iter()
        .flatten()
        .filter(|row| row["command"] == command)
        .count();
    let (passed, failed, skipped) = test_run_counts(run);
    // The oracle stores at most 32 execution rows. Older summaries stored only counts.
    let truncated = if executions.is_none() {
        passed.saturating_add(failed) > 0
    } else {
        logged >= 32 && passed.saturating_add(failed).saturating_add(skipped) > logged as u64
    };
    if run["status"] == "failed" {
        return matching_executions > 0 || truncated;
    }
    let broad_pass = truncated
        && (executions.is_none() || run["linked_tests"].is_number())
        && skipped <= path_only as u64;
    let complete_pass = if truncated {
        skipped == 0
    } else {
        passed >= logged as u64
    };
    broad_pass || complete_pass && matching_executions >= matching
}

/// Returns failures from the latest judged run of each currently linked command.
fn close_failed_tests(document: &ItemDocument, settings: &Value, mode: &str) -> String {
    if mode == "off"
        || settings["testing"]["record_results_to_items"] != true
        || !ownership_text(document, "duplicate_of").trim().is_empty()
    {
        return String::new();
    }
    let metadata = &document.metadata.extra;
    let tests = metadata
        .get("tests")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let commands = tests
        .iter()
        .filter_map(|test| {
            test["command"]
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
        })
        .collect::<Vec<_>>();
    let path_only = tests.len() - commands.len();
    let runs = metadata
        .get("test_runs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .rev()
        .filter(|run| matches!(run["status"].as_str(), Some("passed" | "failed")))
        .collect::<Vec<_>>();
    let covered = commands
        .iter()
        .filter_map(|command| {
            let count = commands
                .iter()
                .filter(|candidate| *candidate == command)
                .count();
            runs.iter()
                .position(|run| test_run_covers(run, command, count, path_only))
        })
        .collect::<std::collections::BTreeSet<_>>();
    covered
        .into_iter()
        .filter_map(|index| {
            let run = runs[index];
            (run["status"] == "failed").then(|| {
                let (passed, failed, skipped) = test_run_counts(run);
                let total = passed.saturating_add(failed).saturating_add(skipped);
                let rejected = failed.saturating_add(if run["fail_on_skipped_triggered"] == true {
                    skipped
                } else {
                    0
                });
                let run_id = run["run_id"].as_str().unwrap_or_default();
                format!("{rejected} of {total} tests in {run_id}")
            })
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Applies the close validation policy to the latest failing linked-test receipts. `routed`
/// tells that an update closes the item, and `revision` which one that update expected.
fn close_test_warning(
    display_root: &Path,
    request: &CloseItem,
    mode: &str,
    failures: &str,
    routed: bool,
    revision: Option<&str>,
) -> Result<String, PmRustError> {
    let id = &request.id;
    let scope = crate::refusal::mutation_recovery_scope(display_root);
    let rerun = scope.clone().and_then(|mut args| {
        args.extend(["test", id, "--run"].map(str::to_owned));
        args.extend(caller_identity_args(request));
        crate::replay_command("pm", &args)
    });
    if mode == "warn" {
        return Ok(format!(
            "close_linked_test_failed:{id}:{failures}:{}",
            rerun.as_deref().unwrap_or_default()
        ));
    }
    let action = rerun.as_ref().map_or_else(
        || "pm test --run on the same tracker".to_owned(),
        Clone::clone,
    );
    // The recorded run changes the item, so a guard on the revision before it refuses the repeated write.
    let guard = revision.map_or(
        "",
        |_| " with the item_hash that pm get reports after the run",
    );
    let (repeat, exception) = if routed {
        (
            "update",
            "only pm close takes the reason why. It stores the closure and none of the other fields of this update",
        )
    } else {
        ("close", "close with the reason why")
    };
    let required = format!(
        "Record a passing run of all linked tests with {action}, then repeat the same {repeat}{guard}."
    );
    let mut next_steps = vec![required.clone()];
    // The closing summary of an update is its message, which the reason replaces.
    let mut retried = request.clone();
    retried.fields.message.take_if(|_| routed);
    if let Some(retry) = scope.and_then(|scope| {
        warn_close_command(
            scope,
            &retried,
            "<why the failed run does not count>",
            revision,
        )
    }) {
        next_steps.push(format!(
            "Where the failure does not count, {exception}: {retry}"
        ));
    }
    Err(close_refusal(
        format!("Cannot close item {id}: its linked tests failed when they last ran ({failures})."),
        2,
        serde_json::json!({
            "code": "close_linked_test_failed",
            "required": required,
            "why": "The item would say that its work is done while its own record says that a test failed.",
            "recovery": rerun.map_or_else(|| serde_json::json!({}), |command| serde_json::json!({"next_best_command": command})),
            "next_steps": next_steps,
        }),
    ))
}

/// The claim a close clears when another principal still holds it.
///
/// The holder is `claim_principal` when that field is non-blank, otherwise the
/// assignee. A close by that holder, or of an item with no assignee, reports
/// nothing. Credential-bearing identities are redacted like other public receipts.
fn released_claim_by_other(document: &ItemDocument, transition_principal: &str) -> Option<Value> {
    let assignee = ownership_text(document, "assignee");
    if assignee.trim().is_empty() {
        return None;
    }
    let stored = ownership_text(document, "claim_principal");
    let holder = if stored.trim().is_empty() {
        assignee.clone()
    } else {
        stored.trim().to_owned()
    };
    if holder == transition_principal {
        return None;
    }
    let previous_assignee = crate::AuthorIdentity::redact_credentials(&assignee).into_owned();
    let previous_principal = crate::AuthorIdentity::redact_credentials(&holder).into_owned();
    Some(serde_json::json!({
        "previous_assignee": previous_assignee,
        "previous_principal": previous_principal,
    }))
}

/// Keep the missing fields even if the SDK cannot encode the tracker path.
fn close_evidence_guidance(
    display_root: &Path,
    document: &ItemDocument,
    terminal_retry: Option<&CloseFields>,
    follow_up: bool,
) -> Option<Value> {
    let missing = missing_close_fields(document);
    if missing.is_empty() {
        return None;
    }
    let flags: Vec<String> = missing
        .iter()
        .map(|key| format!("--{}", key.replace('_', "-")))
        .collect();
    let (mut guidance, key) = if follow_up {
        (
            serde_json::json!({"kind":"complete_close_evidence","missing":flags}),
            "suggested_command",
        )
    } else {
        (serde_json::json!({"missing":flags}), "suggested_retry")
    };
    let Some(mut args) = crate::command_line::exact_tracker_args(display_root) else {
        return Some(guidance);
    };
    args.extend(["update".to_owned(), document.metadata.id.clone()]);
    for (field, flag) in missing.into_iter().zip(&flags) {
        let value = terminal_retry
            .and_then(|fields| match field {
                "resolution" => fields.resolution.as_deref(),
                "expected_result" => fields.expected_result.as_deref(),
                _ => fields.actual_result.as_deref(),
            })
            .map(crate::orientation::trim_control)
            .filter(|text| !text.is_empty())
            .unwrap_or("<value>");
        // Keep option-like evidence in one argument when the update is replayed.
        if value.starts_with('-') {
            args.push(format!("{flag}={value}"));
        } else {
            args.extend([flag.clone(), value.to_owned()]);
        }
    }
    if terminal_retry.is_some() {
        let hash = history::document_hash(&history::OrderedDocument::from_document(document));
        args.extend(["--expect-hash".to_owned(), hash]);
    }
    if let Some(command) = crate::replay_command("pm", &args) {
        guidance[key] = command.into();
    }
    guidance[format!("{key}_args")] = args.into();
    Some(guidance)
}

/// Rejects impossible ISO calendar dates with the oracle's field-specific guidance.
fn close_calendar(raw: &str) -> Result<String, PmRustError> {
    let value = raw.trim();
    let date = if let Some(prefix) = value
        .get(..10)
        .filter(|prefix| prefix.as_bytes()[4] == b'-' && prefix.as_bytes()[7] == b'-')
    {
        Some((
            prefix.get(..4).unwrap_or_default(),
            prefix.get(5..7).unwrap_or_default(),
            prefix.get(8..10).unwrap_or_default(),
            false,
        ))
    } else {
        value
            .get(..8)
            .filter(|prefix| prefix.bytes().all(|byte| byte.is_ascii_digit()))
            .map(|prefix| {
                (
                    prefix.get(..4).unwrap_or_default(),
                    prefix.get(4..6).unwrap_or_default(),
                    prefix.get(6..8).unwrap_or_default(),
                    true,
                )
            })
    };
    let Some((year, month, day, compact)) = date else {
        return Ok(value.to_owned());
    };
    let (Ok(year), Ok(month_number), Ok(day_number)) =
        (year.parse::<i32>(), month.parse::<u8>(), day.parse::<u8>())
    else {
        return Ok(value.to_owned());
    };
    let month_value = time::Month::try_from(month_number).map_err(|_| close_refusal(format!("Invalid completed-at value \"{raw}\". Month \"{month}\" is out of range — use a month between 01 and 12."),2,serde_json::json!({"field":"completed-at","value":raw})))?;
    let maximum = month_value.length(year);
    if day_number == 0 || day_number > maximum {
        return Err(close_refusal(
            format!(
                "Invalid completed-at value \"{raw}\". {month_value} {year} has {maximum} days, so day \"{day}\" does not exist. Use a real YYYY-MM-DD calendar date."
            ),
            2,
            serde_json::json!({"field":"completed-at","value":raw}),
        ));
    }
    if compact {
        Ok(format!(
            "{year:04}-{month_number:02}-{day_number:02}{}",
            value.get(8..).unwrap_or_default()
        ))
    } else {
        Ok(value.to_owned())
    }
}

/// Applies relative months without overflowing the calendar representation.
fn close_relative_month(base: OffsetDateTime, amount: i64) -> Option<OffsetDateTime> {
    let month_index = (i64::from(base.year()) * 12 + i64::from(u8::from(base.month())) - 1)
        .checked_add(amount)?;
    let year = i32::try_from(month_index.div_euclid(12)).ok()?;
    let month =
        time::Month::January.nth_next(u8::try_from(month_index.rem_euclid(12)).unwrap_or_default());
    let mut day = base.day();
    while time::Date::from_calendar_date(year, month, day).is_err() && day > 1 {
        day -= 1;
    }
    time::Date::from_calendar_date(year, month, day)
        .ok()
        .map(|date| base.replace_date(date))
}

/// Distinguishes malformed relative input from the oracle's runtime date overflow.
fn close_relative_completion(
    value: &str,
    base: OffsetDateTime,
) -> Result<Option<OffsetDateTime>, PmRustError> {
    let Some(amount) = value
        .get(..value.len().saturating_sub(1))
        .and_then(|amount| amount.parse::<i64>().ok())
    else {
        return Ok(None);
    };
    let parsed = match value.as_bytes().last().map(u8::to_ascii_lowercase) {
        Some(b'h') => amount
            .checked_mul(3600)
            .and_then(|seconds| base.checked_add(time::Duration::seconds(seconds))),
        Some(b'd') => amount
            .checked_mul(86400)
            .and_then(|seconds| base.checked_add(time::Duration::seconds(seconds))),
        Some(b'w') => amount
            .checked_mul(604_800)
            .and_then(|seconds| base.checked_add(time::Duration::seconds(seconds))),
        Some(b'm') => close_relative_month(base, amount),
        _ => return Ok(None),
    };
    parsed.map(Some).ok_or_else(|| {
        close_refusal(
            "Invalid time value".to_owned(),
            1,
            serde_json::json!({"code":"unknown_error"}),
        )
    })
}

/// Parses a completion time independently of the tracker close time.
fn close_completion(raw: &str, timestamp: &str) -> Result<String, PmRustError> {
    let Ok(base) = OffsetDateTime::parse(timestamp, &Rfc3339) else {
        return Err(invalid_mutation("invalid closure clock"));
    };
    let value = raw.trim();
    let parsed = if value.eq_ignore_ascii_case("now") {
        Some(base)
    } else if value.starts_with(['+', '-']) {
        close_relative_completion(value, base)?
    } else {
        let value = close_calendar(raw)?;
        OffsetDateTime::parse(&value, &Rfc3339)
            .ok()
            .or_else(|| OffsetDateTime::parse(&format!("{value}T00:00:00Z"), &Rfc3339).ok())
    };
    let Some(parsed) = parsed else {
        let guidance = if value.matches(['+', '-']).count() > 1 && value.starts_with(['+', '-']) {
            "Compound relative expressions like +3d+1h are not supported; use a single relative token (for example +3d) or an ISO/date string."
        } else {
            "Use ISO/date string input, \"now\", or relative +6h/-6h/+1d/-1d/+2w/-2w/+6m/-6m."
        };
        return Err(close_refusal(
            format!("Invalid completed-at value \"{raw}\". {guidance}"),
            2,
            serde_json::json!({"field":"completed-at","value":raw}),
        ));
    };
    Ok(format!(
        "{}.{:03}Z",
        parsed
            .to_offset(time::UtcOffset::UTC)
            .format(
                &time::format_description::parse_borrowed::<2>(
                    "[year]-[month]-[day]T[hour]:[minute]:[second]"
                )
                .unwrap_or_default()
            )
            .unwrap_or_default(),
        parsed.millisecond()
    ))
}

/// A duplicate example is executable advice only if the shell preserves the target.
fn duplicate_examples(id: &str, target: &str) -> Vec<String> {
    crate::replay_command(
        "pm",
        &[
            "close",
            id,
            &format!("Duplicate of {target}"),
            "--duplicate-of",
            target,
        ],
    )
    .into_iter()
    .collect()
}

/// Validates a duplicate target and follows existing duplicate edges without loops.
fn close_duplicate(
    pm_root: &Path,
    display_root: &Path,
    request: &CloseItem,
    clearable: bool,
) -> Result<Option<String>, PmRustError> {
    let id = request.id.as_str();
    let target = request.fields.duplicate_of.as_deref().map(str::trim);
    let Some(target) = target.filter(|target| !target.is_empty()) else {
        return Ok(None);
    };
    // The way out where the mark on the target is wrong, unless the tracker forbids it.
    let steps = |choose: &str| {
        let scope = crate::refusal::mutation_recovery_scope(display_root).filter(|_| clearable);
        let unmark = scope.and_then(|mut args| {
            args.extend(["update", target, "--unset", "duplicate-of"].map(str::to_owned));
            args.extend(caller_identity_args(request));
            crate::replay_command("pm", &args)
        });
        std::iter::once(choose.to_owned())
            .chain(unmark.map(|command| {
                format!(
                    "If {target} is no duplicate, remove its mark with {command}, then retry this close."
                )
            }))
            .collect::<Vec<_>>()
    };
    if target == id {
        return Err(close_refusal(
            "An item cannot be closed as a duplicate of itself.".to_owned(),
            2,
            serde_json::json!({"code":"duplicate_target_self","why":"--duplicate-of must identify the canonical item that should remain open or already represent the work."}),
        ));
    }
    let target_doc = match locate_item(pm_root, target) {
        Ok((_, document)) => document,
        Err(PmRustError::ItemNotFound { .. }) => {
            return Err(close_refusal(
                format!(
                    "Duplicate target \"{target}\" was not found. Create or locate the canonical item first."
                ),
                2,
                serde_json::json!({"code":"duplicate_target_missing","why":"Duplicate closure should point at a real canonical pm item so future dedupe and changelog tooling can trace the relationship.","examples":duplicate_examples(id, target),"next_steps":["Run pm search/list to find the canonical item, then retry with --duplicate-of <id>."]}),
            ));
        }
        Err(error) => return Err(error),
    };
    let initial = ownership_text(&target_doc, "duplicate_of");
    let mut current = initial.trim().to_owned();
    let mut visited = std::collections::BTreeSet::new();
    while !current.is_empty() {
        if current == id {
            return Err(close_refusal(
                format!(
                    "Circular duplicate reference detected. Target \"{target}\" points back to \"{id}\"."
                ),
                2,
                serde_json::json!({"code":"duplicate_target_circular","why":"Circular duplicate relationships create loops for dedupe and status propagation tooling.","next_steps":steps("Choose the existing canonical item as the --duplicate-of target.")}),
            ));
        }
        if !visited.insert(current.clone()) {
            break;
        }
        current = match locate_item(pm_root, &current) {
            Ok((_, document)) => ownership_text(&document, "duplicate_of").trim().to_owned(),
            Err(PmRustError::ItemNotFound { .. }) => String::new(),
            Err(error) => return Err(error),
        };
    }
    if !initial.trim().is_empty() {
        return Err(close_refusal(
            format!(
                "Duplicate target \"{target}\" is already marked as a duplicate of \"{}\".",
                initial.trim()
            ),
            2,
            serde_json::json!({"code":"duplicate_target_is_duplicate","why":"Duplicate closure should point directly at the canonical item, not another duplicate.","examples":duplicate_examples(id, initial.trim()),"next_steps":steps("Use the canonical item referenced by duplicate_of as the --duplicate-of target.")}),
        ));
    }
    Ok(Some(target_doc.metadata.id))
}

/// What a closure is decided on before its item is locked.
struct ClosePlan {
    timestamp: String,
    /// Runtime settings with the schema files applied.
    settings: Value,
    lifecycle: crate::list_registry::Lifecycle,
    mark: duplicate_mark::MarkSchema,
    duplicate: Option<String>,
    reason: Option<String>,
    /// Closure validation: off, warn or strict.
    mode: String,
    completed: String,
}

/// Resolves the target, the reason and the clocks of a closure. `routed` tells that an
/// update names the close status.
fn plan_close(
    pm_root: &Path,
    display_root: &Path,
    request: &CloseItem,
    timestamp: String,
    routed: bool,
) -> Result<ClosePlan, PmRustError> {
    let (settings, lifecycle) = crate::ownership::runtime_settings(pm_root).and_then(|value| {
        crate::list_registry::Lifecycle::load(pm_root).map(|lifecycle| (value, lifecycle))
    })?;
    let mark = duplicate_mark::schema(pm_root, &settings)?;
    let duplicate = close_duplicate(pm_root, display_root, request, mark.clearable)?;
    let duplicate_reason = duplicate.as_ref().map(|id| format!("Duplicate of {id}"));
    let reason = [
        Some(request.reason.as_str()),
        duplicate_reason.as_deref(),
        request.fields.resolution.as_deref(),
        request.fields.message.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .find(|text| !text.is_empty())
    .map(str::to_owned);
    if reason.is_none()
        && settings["governance"]["require_close_reason"]
            .as_bool()
            .unwrap_or(true)
    {
        return Err(close_refusal(
            "Close reason text is required because governance.require_close_reason is enabled"
                .to_owned(),
            2,
            close_reason_guidance(routed, &lifecycle.close_status()),
        ));
    }
    let mode = close_mode(request.fields.validate_close.as_deref(), &settings)?;
    let completed = match &request.fields.completed_at {
        Some(raw) => close_completion(raw, &timestamp)?,
        None => timestamp.clone(),
    };
    Ok(ClosePlan {
        timestamp,
        settings,
        lifecycle,
        mark,
        duplicate,
        reason,
        mode,
        completed,
    })
}

/// Says how to give the reason that the tracker requires, for a close or a closing update.
fn close_reason_guidance(routed: bool, status: &str) -> Value {
    let (operation, required, examples) = if routed {
        (
            "update",
            "Provide an author-controlled closing summary as the close reason. A message counts as one unless the update unsets the reason.",
            vec![
                format!("pm update <id> --status {status} --close-reason \"<closing summary>\""),
                format!("pm update <id> --status {status} --message \"<closing summary>\""),
            ],
        )
    } else {
        (
            "close",
            "Provide an author-controlled closing summary as the reason, message, resolution, or duplicate target.",
            [
                "pm close <id> \"Done: <what changed and why>\"",
                "pm close <id> --reason \"<closing summary>\"",
                "pm close <id> -m \"<closing summary>\"",
                "pm close <id> --duplicate-of <canonical-id>",
            ]
            .map(str::to_owned)
            .to_vec(),
        )
    };
    serde_json::json!({
        "code": "close_reason_required",
        "required": required,
        "why": "governance.require_close_reason is enabled, so tools must not invent immutable closure evidence.",
        "examples": examples,
        "next_steps": [
            format!("Re-run the {operation} operation with a closing summary."),
            "To stop requiring reasons, run: pm config set governance-require-close-reason --policy disabled",
        ],
    })
}

/// Closes an item, returning durable state and the published compact receipt.
pub(crate) fn close_item(
    pm_root: &Path,
    display_root: &Path,
    request: &CloseItem,
) -> Result<MutationResult, PmRustError> {
    let settings = read_settings(pm_root)?;
    let timestamp = validate_mutation_request(&request.author, request.timestamp.as_deref())?;
    let plan = plan_close(pm_root, display_root, request, timestamp, false)?;
    let lock = acquire_lock(
        pm_root,
        &request.id,
        &request.author,
        &settings,
        request.force_stale_lock || request.fields.force,
        lock_wait_budget(
            std::env::var("PM_LOCK_WAIT_MS").ok().as_deref(),
            settings.locks.wait_ms,
        ),
    )?;
    let (item_path, history_path, before) = recover_fenced_item(
        pm_root,
        "close",
        &request.id,
        &lock,
        settings.locks.ttl_seconds,
    )?;
    #[cfg(test)]
    tests::after_item_read();
    let locked = LockedItem {
        lock: &lock,
        item_path: &item_path,
        history_path: &history_path,
        before: &before,
    };
    close_locked(
        pm_root,
        display_root,
        request,
        &settings,
        plan,
        None,
        &locked,
    )
}

/// Writes one closure of a locked item. The other fields of a closing update are its
/// `edits`, so a refusal of either leaves the item as it was.
#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "Keep closure validation and receipt assembly in published commit order"
)]
fn close_locked(
    pm_root: &Path,
    display_root: &Path,
    request: &CloseItem,
    settings: &MutationSettings,
    plan: ClosePlan,
    edits: Option<(&UpdateItem, &UpdateOptions)>,
    locked: &LockedItem<'_>,
) -> Result<MutationResult, PmRustError> {
    let ClosePlan {
        timestamp,
        settings: value,
        lifecycle,
        mark,
        duplicate,
        reason,
        mode,
        completed,
    } = plan;
    let before = locked.before;
    // GH-1904: a canceled item closes under the ordinary rules; only a second closure of an
    // item already in the close status is a repeat closure (terminal_state_conflict).
    if lifecycle.closes(&before.metadata.status) && !request.fields.force {
        let mut context = serde_json::json!({"code":"terminal_state_conflict"});
        if let Some(recovery) =
            close_evidence_guidance(display_root, before, Some(&request.fields), false)
        {
            context["recovery"] = recovery;
        }
        return Err(close_refusal(
            format!(
                "Item {} is already terminal; use pm update to append acceptance evidence, or --force only for an intentional repeat closure.",
                request.id
            ),
            4,
            context,
        ));
    }
    let routed = edits.is_some();
    let owner = ownership_text(before, "assignee");
    let principal = ownership_text(before, "claim_principal");
    let principal = if principal.is_empty() {
        owner.as_str()
    } else {
        &principal
    };
    let mut warnings = Vec::new();
    if !owner.trim().is_empty()
        && principal != crate::ownership::caller_principal(&request.author)
        && !request.fields.force
    {
        if settings.governance.policy() == "strict" {
            return Err(owner_conflict(
                Some(&owner),
                format!(
                    "Item {} is assigned to {}. Use --force to override.",
                    request.id,
                    crate::AuthorIdentity::redact_credentials(owner.trim())
                ),
                serde_json::json!({"code":"ownership_conflict"}),
            ));
        }
        if settings.governance.policy() == "warn" {
            warnings.push(format!(
                "ownership_warning:assignee_conflict:{}:{}",
                request.id,
                crate::AuthorIdentity::redact_credentials(owner.trim())
            ));
        }
    }
    let released_claim =
        released_claim_by_other(before, &crate::ownership::caller_principal(&request.author));
    let mut document = before.clone();
    // GH-1936: the mark of an earlier closure leaves with that closure. Only a schema field
    // that stores the mark puts one on active work on purpose.
    let unmarked = if mark.stored_by_field && !lifecycle.terminal(&before.metadata.status) {
        Vec::new()
    } else {
        duplicate_mark::drop_earlier(&mut document)
    };
    let edited = edits.map_or_else(Vec::new, |(update, options)| {
        apply_update_fields(&mut document, before, update, options)
    });
    let mut inline = Vec::new();
    for (key, option) in [
        ("resolution", &request.fields.resolution),
        ("expected_result", &request.fields.expected_result),
        ("actual_result", &request.fields.actual_result),
    ] {
        if let Some(text) = option
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            document
                .metadata
                .extra
                .insert(key.to_owned(), Value::String(text.to_owned()));
            inline.push(key);
        }
    }
    let mut fallback = Vec::new();
    if let Some(target) = &duplicate {
        document
            .metadata
            .extra
            .insert("duplicate_of".to_owned(), Value::String(target.clone()));
        for (key, text) in duplicate_mark::evidence(target) {
            if ownership_text(&document, key).trim().is_empty() {
                document
                    .metadata
                    .extra
                    .insert(key.to_owned(), Value::String(text));
                fallback.push(key);
            }
        }
    }
    let missing = missing_close_fields(&document);
    if mode != "off" && !missing.is_empty() {
        let labels: Vec<String> = missing
            .iter()
            .map(|key| format!("{key} (--{})", key.replace('_', "-")))
            .collect();
        if mode == "strict" && routed {
            return Err(routed_evidence_refusal(&request.id, &missing, &labels));
        }
        if mode == "strict" {
            let recovery =
                close_evidence_guidance(display_root, &document, None, false).unwrap_or_default();
            return Err(close_refusal(
                format!(
                    "Cannot close item {}: missing {}. Populate fields or use --validate-close warn.",
                    request.id,
                    labels.join(", ")
                ),
                2,
                serde_json::json!({"code":"close_validation_missing_fields","recovery":recovery,"next_steps":["Run the suggested pm update, then retry the original pm close invocation.","Use --validate-close warn only when governance permits an evidenced exception."]}),
            ));
        }
        warnings.push(format!(
            "close_validation_missing_fields:{}:{}",
            request.id,
            labels.join(",")
        ));
    }
    let workspace = crate::Workspace::opened(pm_root);
    let mut children: Vec<String> = workspace
        .read_items()?
        .into_iter()
        .filter(|item| {
            item.metadata.parent.as_deref() == Some(&request.id)
                && !lifecycle.terminal(&item.metadata.status)
        })
        .map(|item| item.metadata.id)
        .collect();
    children.sort_by(|left, right| crate::collation::compare(left, right));
    let failed_tests = close_failed_tests(&document, &value, &mode);
    if !children.is_empty() {
        if mode == "strict" {
            return Err(active_children_refusal(
                display_root,
                request,
                &children,
                !failed_tests.is_empty(),
                routed,
            ));
        }
        warnings.push(format!(
            "{}:{}:{}",
            if mode == "off" {
                "closed_with_active_children"
            } else {
                "close_validation_active_children"
            },
            request.id,
            children.join(",")
        ));
    }
    if !failed_tests.is_empty() {
        let revision = history::document_hash(&OrderedDocument::from_document(before));
        warnings.push(close_test_warning(
            display_root,
            request,
            &mode,
            &failed_tests,
            routed,
            edits.and_then(|(_, options)| options.expect_hash.as_ref().map(|_| revision.as_str())),
        )?);
    }
    // GH-1904: a closure stores its own reason and completion time, so the ones that
    // an earlier terminal status left behind are dropped first. An item already in the
    // close status keeps its closure, so nothing is dropped there.
    // GH-1931: work that was done before it was closed keeps the time it was done.
    let mut dropped = Vec::new();
    if lifecycle.terminal(&before.metadata.status) && !lifecycle.closes(&before.metadata.status) {
        let done = lifecycle.role(&before.metadata.status, "terminal_done");
        for key in ["close_reason", "completed_at"] {
            if !(done && key == "completed_at") && document.metadata.extra.remove(key).is_some() {
                dropped.push(key);
            }
        }
    }
    let keeps_completion = document.metadata.extra.contains_key("completed_at");
    let mut changed = vec!["status", "closed_at"];
    document.metadata.status = lifecycle.close_status();
    document
        .metadata
        .extra
        .insert("closed_at".to_owned(), Value::String(timestamp.clone()));
    if request.fields.completed_at.is_some() || !keeps_completion {
        document
            .metadata
            .extra
            .insert("completed_at".to_owned(), Value::String(completed));
        changed.push("completed_at");
    }
    if let Some(reason) = reason {
        document
            .metadata
            .extra
            .insert("close_reason".to_owned(), Value::String(reason));
        changed.push("close_reason");
    }
    changed.extend(inline);
    if duplicate.is_some() {
        changed.push("duplicate_of");
        changed.extend(fallback);
    }
    for field in ["claim_principal", "assignee"] {
        if document.metadata.extra.remove(field).is_some() {
            changed.push(field);
        }
    }
    if let Some(released) = &released_claim {
        warnings.push(claim_released_warning(&request.id, released));
    }
    let previous_blocker = ownership_text(&document, "blocked_by");
    let mut blockers = Vec::new();
    if !previous_blocker.trim().is_empty() {
        blockers.push(previous_blocker.trim().to_owned());
    }
    if let Some(deps) = document
        .metadata
        .extra
        .get("dependencies")
        .and_then(Value::as_array)
    {
        for dep in deps {
            if dep["kind"] == "blocked_by"
                && let Some(id) = dep["id"].as_str()
                && !blockers.iter().any(|prior| prior == id)
            {
                blockers.push(id.to_owned());
            }
        }
    }
    for key in ["blocked_by", "blocked_reason"] {
        if document.metadata.extra.remove(key).is_some() {
            changed.push(key);
        }
    }
    if !blockers.is_empty() {
        warnings.push(format!(
            "closed_preserved_predecessors:{}:{}",
            request.id,
            blockers.join(",")
        ));
    }
    // The receipt also names evidence that was dropped and not written again, and other edits.
    dropped.extend(
        unmarked
            .into_iter()
            .filter(|(key, value)| document.metadata.extra.get(*key) != Some(value))
            .map(|(key, _)| key),
    );
    dropped.extend(edited);
    for key in dropped {
        if !changed.contains(&key) {
            changed.push(key);
        }
    }
    document.metadata.updated_at.clone_from(&timestamp);
    let recovery = if mode == "warn" {
        close_evidence_guidance(display_root, &document, None, true)
    } else {
        None
    };
    let mut receipt = serde_json::json!({"id":document.metadata.id,"status":document.metadata.status,"changed_field_count":changed.len()});
    if let Some(reason) = document.metadata.extra.get("close_reason") {
        receipt["close_reason"] = reason.clone();
    }
    if !warnings.is_empty() {
        receipt["warnings"] = serde_json::json!(warnings);
    }
    if let Some(recovery) = recovery {
        receipt["follow_up"] = recovery;
    }
    let completion_source = if request.fields.completed_at.is_some() {
        "asserted"
    } else if keeps_completion {
        "existing"
    } else {
        "close_time"
    };
    let mut completion = serde_json::json!({"timestamp":document.metadata.extra["completed_at"],"source":completion_source});
    if completion_source == "close_time"
        && let Some(path) = display_root.to_str()
    {
        let args = [
            "--pm-path",
            path,
            "update",
            &request.id,
            "--completed-at",
            "<ISO>",
        ];
        if let Some(command) = crate::replay_command("pm", &args) {
            completion["hint"] = serde_json::json!(format!(
                "completed_at defaults to the close time. If work finished earlier, correct it with {command}."
            ));
        }
    }
    receipt["completion"] = completion.clone();
    if let Some(released) = released_claim {
        receipt["released_claim"] = released;
    }
    let _gate = fence_item(
        pm_root,
        &request.id,
        locked.lock,
        settings.locks.ttl_seconds,
    )?;
    let mut result = commit_mutation_with_context(
        pm_root,
        "close",
        before,
        document,
        &timestamp,
        &request.author,
        request.provenance_role.as_deref(),
        request.fields.message.as_deref(),
        locked.item_path,
        locked.history_path,
        Some(
            serde_json::json!({"completion":{"timestamp":completion["timestamp"],"source":completion["source"]}}),
        ),
    )?;
    if routed {
        warnings.push("auto_routed_from_update_to_close".to_owned());
        result.update_changed_field_count = changed.len();
        result.warnings = warnings;
        result.released_claim = receipt.get("released_claim").cloned();
        return Ok(result);
    }
    result.close_changed_fields = changed.into_iter().map(str::to_owned).collect();
    result.close_receipt = Some(receipt);
    Ok(result)
}

/// Extracts canonical string ownership metadata without inventing defaults.
fn ownership_text(document: &ItemDocument, field: &str) -> String {
    match document.metadata.extra.get(field) {
        Some(Value::String(value)) => value.clone(),
        _ => String::new(),
    }
}

/// Builds a typed published refusal with its structured guidance.
pub(crate) fn ownership_refusal(detail: String, context: Value) -> PmRustError {
    owner_conflict(None, detail, context)
}

/// Registers any legacy holder before projecting every public field of its refusal.
fn owner_conflict(holder: Option<&str>, detail: String, context: Value) -> PmRustError {
    let (detail, context) = crate::refusal::sdk_fields(detail, context, holder);
    PmRustError::OwnershipRefusal { detail, context }
}

/// Describes assignment provenance from the same evidence used by the refusal.
fn ownership_phrase(evidence: &Value, assignee: &str) -> String {
    format!(
        "{} {assignee}",
        if evidence["claim_source"] == "claim" {
            "claimed by"
        } else {
            "assigned to"
        }
    )
}

/// Decodes the publisher's own lease before checking its expiry.
fn ownership_lock_stale(raw: &str, timestamp: &str, ttl_seconds: u64) -> bool {
    lock_entry_stale(
        &crate::strict_json::from_str(raw).unwrap_or(Value::Null),
        timestamp,
        ttl_seconds,
    )
}

/// Compares a decoded lock receipt's creation time against the supplied TTL.
fn lock_entry_stale(entry: &Value, timestamp: &str, ttl_seconds: u64) -> bool {
    let created = entry["created_at"].as_str().unwrap_or_default();
    match OffsetDateTime::parse(created, &Rfc3339) {
        Ok(created) => {
            let now =
                OffsetDateTime::parse(timestamp, &Rfc3339).unwrap_or(OffsetDateTime::UNIX_EPOCH);
            now.unix_timestamp_nanos() - created.unix_timestamp_nanos()
                > i128::from(ttl_seconds) * 1_000_000_000
        }
        Err(_) => true,
    }
}

/// Names a lock whose read the system refused. Windows refuses it while a removal is
/// still pending, and no error code tells that from another refusal.
const UNREAD_LOCK: &str = if cfg!(windows) {
    "lock_info_delete_pending"
} else {
    "lock_info_read_failed"
};

/// Reports a lock receipt that cannot be used for owner identification or garbage collection.
fn lock_receipt_warning(receipt: &serde_json::Result<Value>) -> Option<&'static str> {
    match receipt {
        #[cfg(unix)]
        Err(error) if error.is_io() => Some(UNREAD_LOCK),
        Err(_) => Some("lock_info_invalid_json"),
        Ok(value) => {
            if value["id"].is_string()
                && value["pid"].is_number()
                && value["owner"].is_string()
                && value["created_at"].is_string()
                && value["ttl_seconds"].is_number()
                && value.get("token").is_none_or(|token| {
                    token
                        .as_str()
                        .is_some_and(|token| !crate::orientation::trim_control(token).is_empty())
                })
            {
                None
            } else {
                Some("lock_info_invalid_shape")
            }
        }
    }
}

/// Retry advice for stale locks before any part of a command has committed.
pub(crate) const RETRY_STALE_LOCK: &str = "Remove the expired lease, then retry the same command.";

/// Checks GC eligibility using the receipt's own timestamp and TTL.
#[allow(
    clippy::cast_precision_loss,
    reason = "the published GC compares JavaScript numbers"
)]
fn gc_can_remove_lock(receipt: &Value, timestamp: &str) -> bool {
    let created = receipt["created_at"]
        .as_str()
        .and_then(claim_activity::parse_stored_timestamp);
    let now = claim_activity::parse_stored_timestamp(timestamp);
    created
        .zip(now)
        .zip(receipt["ttl_seconds"].as_f64())
        .is_some_and(|((created, now), ttl)| (now - created) as f64 > ttl * 1_000.0)
}

/// Explains an expired incumbent observed while holding the cleanup gate.
fn stale_ownership_lock_refusal(
    pm_root: &Path,
    id: &str,
    receipt: &serde_json::Result<Value>,
    timestamp: &str,
) -> PmRustError {
    let path = format!("locks/{id}.lock");
    let warning = lock_receipt_warning(receipt);
    let suffix = warning.map_or_else(String::new, |warning| format!(" ({warning})"));
    let mut steps = if warning.is_none()
        && receipt
            .as_ref()
            .is_ok_and(|value| gc_can_remove_lock(value, timestamp))
    {
        crate::refusal::stale_lock_cleanup_steps(pm_root)
    } else {
        let gc_note = crate::refusal::STALE_LOCK_GC_SUFFIX;
        vec![format!(
            "Remove {path} from the selected tracker once its owner is confirmed gone.{gc_note}"
        )]
    };
    steps.push(RETRY_STALE_LOCK.to_owned());
    ownership_refusal(
        format!(
            "Lock {id} is stale{suffix}; remove the expired lease, or rerun with --force where this command accepts it"
        ),
        serde_json::json!({
            "code": "stale_lock_requires_override",
            "required": RETRY_STALE_LOCK,
            "next_steps": steps,
            "why": format!("The lease in {path} is past its TTL, and force_required_for_stale_lock keeps an expired lease until it is removed explicitly."),
            "details": {"lock_id":id,"lock_path":path}
        }),
    )
}

/// Converts exhausted ownership lock contention to the published conflict.
fn ownership_lock_refusal(pm_root: &Path, id: &str, waited_ms: u128) -> PmRustError {
    let path = pm_root.join("locks").join(format!("{id}.lock"));
    let (value, ownerless) = match fs::read(&path) {
        Ok(bytes) => {
            let receipt = serde_json::from_str::<Value>(&String::from_utf8_lossy(&bytes));
            let ownerless = lock_receipt_warning(&receipt);
            (receipt.unwrap_or_default(), ownerless)
        }
        Err(source) if source.kind() == ErrorKind::NotFound => (Value::Null, None),
        // The refused read says nothing about the owner. The exclusive handle that
        // blocked the acquisition on Windows refuses this read as well.
        Err(source) if lock_error_is_contention(&path, &source) => (Value::Null, Some(UNREAD_LOCK)),
        Err(source) => return PmRustError::Io { path, source },
    };
    let owner = value["owner"].as_str().unwrap_or_default();
    let owner_suffix = if owner.is_empty() || ownerless.is_some() {
        String::new()
    } else {
        format!(
            " (owner {})",
            crate::AuthorIdentity::redact_credentials(owner)
        )
    };
    let waited = if waited_ms == 0 {
        String::new()
    } else {
        format!(" after waiting {waited_ms}ms")
    };
    let owner_state = crate::lock_owner::inspect(&value);
    let (reason, known) = ownerless.map_or_else(
        || {
            (
                format!("lock_owner_{owner_state}"),
                format!("owner process {owner_state}"),
            )
        },
        |warning| (warning.to_owned(), format!("owner unknown: {warning}")),
    );
    let mut required = "Wait for the owner to release the lock, then retry the same operation. Set PM_LOCK_WAIT_MS to a larger bounded millisecond budget when contention is expected.".to_owned();
    let inspect = crate::refusal::mutation_recovery_scope(pm_root).and_then(|mut args| {
        args.extend(["gc", "--scope", "locks", "--dry-run"].map(str::to_owned));
        crate::replay_command("pm", &args)
    });
    if let Some(inspect) = inspect {
        required.push_str(" Inspect stale receipts with ");
        required.push_str(&inspect);
        required.push('.');
    }
    if ownerless.is_some() {
        required.push_str(" When no pm command is running any more, remove ");
        required.push_str(&crate::command_line::path_from_current_directory(&path));
        required.push('.');
    }
    owner_conflict(
        Some(owner),
        format!("Item {id} is locked{owner_suffix} ({known}){waited}"),
        serde_json::json!({"code":"lock_conflict","item_id":id,"reason":reason,"required":required,"recovery":{"retry_after_ms":250}}),
    )
}

/// Applies a collection edit under the same lock, recovery and history boundary as other writes.
#[allow(clippy::too_many_lines)]
pub(crate) fn collection_item(
    pm_root: &Path,
    id: &str,
    key: &str,
    options: &crate::CollectionOptions,
    mut edit: crate::collections::Edit,
    retry_scope: Option<(&Path, &Path)>,
) -> Result<(ItemDocument, crate::collections::CollectionChange), PmRustError> {
    let settings = read_settings(pm_root)?;
    let timestamp = validate_mutation_request(&options.author, options.timestamp.as_deref())?;
    if let Some(identity) = &options.identity {
        crate::AuthorIdentity::validate_credentials(&identity.author, identity.source)?;
        crate::AuthorIdentity::validate_credentials(&identity.principal, "claim_principal")?;
    }
    let wait_ms = lock_wait_budget(
        std::env::var("PM_LOCK_WAIT_MS").ok().as_deref(),
        settings.locks.wait_ms,
    );
    let started = Instant::now();
    let lock = acquire_lock(
        pm_root,
        id,
        &options.author,
        &settings,
        options.force,
        wait_ms,
    )
    .map_err(|error| match error {
        PmRustError::LockConflict { .. } => ownership_lock_refusal(
            pm_root,
            id,
            if wait_ms == 0 {
                0
            } else {
                started.elapsed().as_millis()
            },
        ),
        error => error,
    })?;
    let operation = match key {
        "files" => "files_add",
        "docs" => "docs_add",
        _ if edit.adds.is_empty() => "tests_remove",
        _ => "tests_add",
    };
    let (item_path, history_path, before) =
        recover_fenced_item(pm_root, operation, id, &lock, settings.locks.ttl_seconds).map_err(
            |error| match error {
                PmRustError::ItemNotFound { .. } => crate::collections::missing(pm_root, id),
                error => error,
            },
        )?;
    #[cfg(test)]
    tests::after_item_read();
    let owner = ownership_text(&before, "assignee");
    let principal = ownership_text(&before, "claim_principal");
    let caller_principal = options.identity.as_ref().map_or_else(
        || crate::ownership::caller_principal(&options.author),
        |identity| identity.principal.clone(),
    );
    if !owner.trim().is_empty()
        && (if principal.is_empty() {
            &owner
        } else {
            &principal
        })
        .as_str()
            != caller_principal
        && !options.force
        && settings.governance.policy() == "strict"
    {
        return Err(owner_conflict(
            Some(&owner),
            format!(
                "Item {id} is assigned to {}. Use --force to override.",
                crate::AuthorIdentity::redact_credentials(owner.trim())
            ),
            serde_json::json!({"code":"ownership_conflict"}),
        ));
    }
    let source = if key == "tests" && !edit.adds.is_empty() {
        crate::collections::source_ref(pm_root)
    } else {
        None
    };
    for add in &mut edit.adds {
        if key == "tests" {
            add["provenance"] = serde_json::json!({"author":options.author,"created_at":timestamp,"source_kind":"local_mutation"});
            if let Some(source) = &source {
                add["provenance"]["source_ref"] = serde_json::json!(source);
            }
            if let Some(note) = add.as_object_mut().and_then(|map| map.shift_remove("note")) {
                add["note"] = note;
            }
        } else if let Some(note) = options
            .note
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && add.get("note").is_none()
        {
            add["note"] = serde_json::json!(note);
        }
    }
    let current = before
        .metadata
        .extra
        .get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let outcomes = if key == "tests" {
        Vec::new()
    } else {
        crate::collections::reconcile_artifact_notes(
            id,
            key,
            &current,
            &mut edit,
            options,
            retry_scope,
        )?
    };
    let (rows, removed, matched) = crate::collections::merge(
        key,
        &current,
        &edit,
        key == "files" && options.append_stable,
    );
    if key == "tests" && (!edit.removes.is_empty() || !edit.indices.is_empty()) && matched == 0 {
        return Err(crate::collections::refusal(
            "No linked tests matched the requested removal selector",
            3,
            serde_json::json!({"code":"linked_test_remove_no_match","unmatched":edit.removes.iter().map(|(kind,value)|format!("{kind}={value}")).chain(edit.indices.iter().map(|i|format!("index={i}"))).collect::<Vec<_>>(),"required":"List linked tests and retry with an exact command/path or a current 1-based --remove-index.","examples":[crate::render_pm_command(["test",id,"--list"]),crate::render_pm_command(["test",id,"--remove-index","1"])]}),
        ));
    }
    let mutation =
        crate::collections::CollectionChange::between(&current, &rows, removed, matched, outcomes);
    if !mutation.changed {
        return Ok((before, mutation));
    }
    let mut document = before.clone();
    if rows.is_empty() {
        document.metadata.extra.remove(key);
    } else {
        document
            .metadata
            .extra
            .insert(key.to_owned(), Value::Array(rows));
    }
    document.metadata.updated_at.clone_from(&timestamp);
    let _gate = fence_item(pm_root, id, &lock, settings.locks.ttl_seconds)?;
    let result = commit_mutation(
        pm_root,
        operation,
        &before,
        document,
        &timestamp,
        &options.author,
        None,
        options.message.as_deref(),
        &item_path,
        &history_path,
    )?;
    Ok((result.item, mutation))
}

/// Executes asserted ownership transactions for the SDK contract tests.
#[cfg(test)]
#[allow(clippy::too_many_lines)]
pub(crate) fn ownership_item(
    pm_root: &Path,
    request: &OwnershipItem,
    claim: bool,
) -> Result<OwnershipResult, PmRustError> {
    ownership_item_with_options(
        pm_root,
        request,
        if claim {
            crate::ownership::OwnershipAction::Claim
        } else {
            crate::ownership::OwnershipAction::Release
        },
        &crate::OwnershipOptions::default(),
        &mut || Ok(()),
        &mut |_, _| {},
    )
}

/// Applies explicit principal and approved release bypass within the ownership lock.
#[allow(clippy::too_many_lines)]
pub(crate) fn ownership_item_with_options(
    pm_root: &Path,
    request: &OwnershipItem,
    action: crate::ownership::OwnershipAction,
    options: &crate::OwnershipOptions,
    prepare: &mut dyn FnMut() -> Result<(), PmRustError>,
    publish: &mut dyn FnMut(&mut OwnershipResult, bool),
) -> Result<OwnershipResult, PmRustError> {
    let settings = read_settings(pm_root)?;
    let timestamp = validate_mutation_request(&request.author, request.timestamp.as_deref())?;
    reject_future_timestamp(&timestamp)?;
    let caller_principal = options.identity.as_ref().map_or_else(
        || crate::ownership::caller_principal(&request.author),
        |identity| identity.principal.clone(),
    );
    crate::AuthorIdentity::validate_credentials(&caller_principal, "claim_principal")?;
    let claim = action == crate::ownership::OwnershipAction::Claim;
    let operation = if claim { "claim" } else { "release" };
    let wait_ms = lock_wait_budget(
        std::env::var("PM_LOCK_WAIT_MS").ok().as_deref(),
        settings.locks.wait_ms,
    );
    let lock_started = Instant::now();
    let lock = match acquire_lock(
        pm_root,
        &request.id,
        &request.author,
        &settings,
        request.force,
        wait_ms,
    ) {
        Ok(lock) => lock,
        Err(PmRustError::LockConflict { .. }) => {
            return Err(ownership_lock_refusal(
                pm_root,
                &request.id,
                if wait_ms == 0 {
                    0
                } else {
                    lock_started.elapsed().as_millis()
                },
            ));
        }
        Err(error) => return Err(error),
    };
    let (item_path, history_path, before) = recover_fenced_item(
        pm_root,
        operation,
        &request.id,
        &lock,
        settings.locks.ttl_seconds,
    )?;
    let assignee = ownership_text(&before, "assignee");
    let principal = ownership_text(&before, "claim_principal");
    let public_assignee = crate::AuthorIdentity::redact_credentials(&assignee);
    let principal = if principal.trim().is_empty() {
        assignee.as_str()
    } else {
        principal.trim()
    };
    let mut previous_assignee = if assignee.trim().is_empty() {
        None
    } else {
        Some(public_assignee.to_string())
    };
    let foreign = previous_assignee.is_some() && principal != caller_principal;
    let ended = !claim
        && foreign
        && !options.release_bypass
        && claim_activity::ended_by_close(&history_path, &caller_principal);
    let mut document = before.clone();
    let mut warnings = Vec::new();
    let mut suggestions = Vec::new();
    let mut skipped = None;
    let mut changed = 0;
    let registry = if claim {
        Some(crate::list_registry::Lifecycle::load(pm_root)?)
    } else {
        None
    };
    let terminal = registry
        .as_ref()
        .is_some_and(|registry| registry.terminal(&before.metadata.status));
    if claim {
        if terminal && !request.force {
            return Err(ownership_refusal(
                format!("Cannot claim terminal item {} without --force", request.id),
                serde_json::json!({}),
            ));
        }
        if foreign {
            if request.if_available {
                skipped = Some(true);
                warnings.push(format!("claim_skipped_held_by:{public_assignee}"));
            } else if !request.force {
                let evidence = claim_activity::evidence(
                    &history_path,
                    &before,
                    &assignee,
                    &timestamp,
                    settings
                        .mutation_guard
                        .as_ref()
                        .map_or_else(claim_activity::default_threshold, |guard| {
                            guard.stale_in_progress_hours
                        }),
                );
                let phrase = ownership_phrase(&evidence, &public_assignee);
                let activity = &evidence["claim_activity"];
                let policy = &activity["stale_policy"];
                let mut steps = vec![
                    "Run pm next to pick a different unclaimed item.".to_owned(),
                    "Re-run with --if-available to treat a held item as a no-op skip.".to_owned(),
                ];
                if policy["stale"] == true {
                    steps.push(format!(
                        "Re-run with --takeover-stale: the claim has been idle {}h, past {}={}.",
                        activity["idle_hours"],
                        policy["setting"].as_str().unwrap_or_default(),
                        policy["threshold_hours"]
                    ));
                }
                steps.push(
                    "Re-run with --force only when taking over the item is coordinated.".to_owned(),
                );
                return Err(owner_conflict(
                    Some(&assignee),
                    format!(
                        "Item {} is already {phrase}. Use --force to take over, or --if-available to skip without failing.",
                        request.id
                    ),
                    serde_json::json!({
                        "code":"already_claimed_by",
                        "item_id":request.id,
                        "claimed_by":public_assignee,
                        "claimed_at":evidence["claimed_at"],
                        "claim_source":evidence["claim_source"],
                        "claim_activity":evidence["claim_activity"],
                        "why":"Claim is an atomic test-and-set so parallel agents never proceed believing they own the same item.",
                        "next_steps":steps
                    }),
                ));
            } else {
                warnings.push(format!(
                    "claim_takeover:{public_assignee}->{}",
                    request.author
                ));
            }
        }
        if skipped.is_none() {
            for field in ["assignee", "claim_principal"] {
                let value = Value::String(if field == "claim_principal" {
                    caller_principal.clone()
                } else {
                    request.author.clone()
                });
                if document.metadata.extra.get(field) != Some(&value) {
                    changed += 1;
                }
                document.metadata.extra.insert(field.to_owned(), value);
            }
        }
    } else if ended {
        previous_assignee = None;
        let holder = public_assignee.trim();
        warnings.push(format!(
            "release_claim_ended_by_close:{}:{holder}",
            request.id
        ));
        suggestions.push(format!("A close of {} already ended your claim; {holder} claimed it afterwards and keeps it. The item was not changed.", request.id));
    } else {
        if foreign
            && !request.force
            && !options.release_bypass
            && settings.governance.policy() == "warn"
        {
            warnings.push(format!(
                "ownership_warning:assignee_conflict:{}:{}",
                request.id,
                public_assignee.trim()
            ));
        }
        if foreign
            && !request.force
            && !options.release_bypass
            && settings.governance.policy() == "strict"
        {
            return Err(owner_conflict(
                Some(&assignee),
                format!(
                    "Item {} is assigned to {}. Use --force to override.",
                    request.id,
                    public_assignee.trim()
                ),
                serde_json::json!({
                    "code":"ownership_conflict",
                    "required":"For approved non-owner handoffs, prefer the ownership-release bypass before considering --force.",
                    "examples":["pm release pm-a1b2 --author \"reviewer\" --force"],
                    "next_steps":["Use the package-provided ownership-release bypass for handoffs that only clear assignee metadata.","Use --force only when an explicit override is approved for broader ownership conflicts."]
                }),
            ));
        }
        if !assignee.is_empty() || !ownership_text(&document, "claim_principal").is_empty() {
            changed = 2;
            document.metadata.extra.remove("assignee");
            document.metadata.extra.remove("claim_principal");
        }
        if document.metadata.status == "in_progress" {
            warnings.push("released_unclaimed_in_progress".to_owned());
            suggestions.push(format!("{} remains in_progress and unclaimed. If work is paused, run {} to move it to open.", request.id, crate::render_pm_command(["release", &request.id, "--pause"])));
        }
    }
    let start = if let Some(registry) = registry.as_ref().filter(|_| {
        skipped.is_none() && (options.start || crate::lifecycle_admission::explicit_claim())
    }) {
        let phase = if options.start {
            crate::lifecycle_admission::Phase::AtomicStart
        } else {
            crate::lifecycle_admission::Phase::Claim
        };
        // A claim that only changes how its holder holds the item takes it from nobody.
        let takes_item = previous_assignee.is_none() || foreign;
        let admission = crate::lifecycle_admission::admit_lifecycle_transition(
            pm_root, request, &document, phase, takes_item, registry,
        )?;
        warnings.extend(admission.warnings);
        if options.start {
            let from = document.metadata.status.clone();
            changed += usize::from(from != admission.status);
            document.metadata.status = admission.status;
            Some(serde_json::json!({"from_status":from,"to_status":document.metadata.status}))
        } else {
            None
        }
    } else {
        None
    };
    // Refused and skipped contenders never decode unrelated item payloads.
    // Recovery and the target's atomic ownership checks already hold this lock.
    let gate = if skipped.is_none() {
        prepare()?;
        Some(fence_item(
            pm_root,
            &request.id,
            &lock,
            settings.locks.ttl_seconds,
        )?)
    } else {
        None
    };
    // Claim skips history on no-op; release deliberately records even an empty patch.
    if (!claim && !ended) || changed > 0 {
        let timestamp = if action == crate::ownership::OwnershipAction::ReleaseAfterClose
            && OffsetDateTime::parse(&before.metadata.updated_at, &Rfc3339)
                .ok()
                .is_none_or(|stored| {
                    Some(stored) > OffsetDateTime::parse(&timestamp, &Rfc3339).ok()
                }) {
            // A revision whose clock cannot be compared must stay available for repair.
            validate_timestamp(&before.metadata.updated_at)?;
            &before.metadata.updated_at
        } else {
            &timestamp
        };
        document.metadata.updated_at.clone_from(timestamp);
        document = commit_mutation(
            pm_root,
            operation,
            &before,
            document,
            timestamp,
            &request.author,
            request.provenance_role.as_deref(),
            request.message.as_deref(),
            &item_path,
            &history_path,
        )?
        .item;
    }
    let claimed_by = if claim {
        Some(if skipped.is_some() {
            public_assignee.into_owned()
        } else {
            request.author.clone()
        })
    } else {
        None
    };
    let released_by = if claim {
        None
    } else {
        Some(request.author.clone())
    };
    let close_reason = match document.metadata.extra.get("close_reason") {
        Some(Value::String(reason)) => Some(reason.clone()),
        _ => None,
    };
    for field in ["author", "assignee", "claim_principal"] {
        if let Some(Value::String(value)) = document.metadata.extra.get_mut(field) {
            let safe = crate::AuthorIdentity::redact_credentials(value);
            if let std::borrow::Cow::Owned(safe) = safe {
                *value = safe;
            }
        }
    }
    let mut receipt = OwnershipResult {
        id: document.metadata.id.clone(),
        status: document.metadata.status.clone(),
        item: document,
        close_reason,
        changed_field_count: changed,
        start,
        claimed_by,
        released_by,
        previous_assignee,
        forced: request.force,
        skipped,
        warnings,
        suggestions,
    };
    // Publish derived state in the same order as the durable ownership changes.
    if receipt.skipped.is_none() {
        publish(
            &mut receipt,
            gate.as_ref()
                .is_some_and(CleanupGate::protects_session_state),
        );
    }
    Ok(receipt)
}

/// Validates a status transition while retaining unconstrained and no-op workflows.
pub(crate) fn validate_lifecycle_transition(
    value: &Value,
    registry: &crate::list_registry::Lifecycle,
    before: &ItemDocument,
    status: &str,
) -> Result<Vec<String>, PmRustError> {
    if value["governance"]["workflow_enforcement"]
        .as_str()
        .is_none_or(|mode| mode == "off")
    {
        return Ok(vec![]);
    }
    let Some(rules) = registry.type_workflows.as_array() else {
        return Ok(vec![]);
    };
    let Some(rule) = rules.iter().find(|rule| {
        rule["type"]
            .as_str()
            .is_some_and(|name| name.eq_ignore_ascii_case(&before.metadata.item_type))
    }) else {
        return Ok(vec![]);
    };
    let Some(transitions) = rule["allowed_transitions"].as_array() else {
        return Ok(vec![]);
    };
    let from = registry.canonical(&before.metadata.status);
    let target = registry.canonical(status);
    if from == target
        || transitions.iter().any(|pair| {
            registry.canonical(pair[0].as_str().unwrap_or_default()) == from
                && registry.canonical(pair[1].as_str().unwrap_or_default()) == target
        })
    {
        return Ok(vec![]);
    }
    let allowed = if transitions.is_empty() {
        "(no transitions allowed)".to_owned()
    } else {
        transitions
            .iter()
            .map(|pair| {
                format!(
                    "{} -> {}",
                    pair[0].as_str().unwrap_or_default(),
                    pair[1].as_str().unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let detail = format!(
        "Disallowed transition for type \"{}\": {} -> {status}. Allowed transitions: {allowed}.",
        before.metadata.item_type, from
    );
    if value["governance"]["workflow_enforcement"] == "strict" {
        Err(crate::collections::refusal(
            detail,
            2,
            serde_json::json!({}),
        ))
    } else {
        Ok(vec![format!("workflow_transition_not_allowed: {detail}")])
    }
}

/// Applies the second start step or the first pause step under an independent lock.
#[allow(clippy::too_many_lines)]
pub(crate) fn lifecycle_status(
    pm_root: &Path,
    request: &OwnershipItem,
    options: &crate::OwnershipOptions,
    start: bool,
) -> Result<Value, PmRustError> {
    let settings = read_settings(pm_root)?;
    let timestamp = validate_mutation_request(&request.author, request.timestamp.as_deref())?;
    reject_future_timestamp(&timestamp)?;
    let principal = options.identity.as_ref().map_or_else(
        || crate::ownership::caller_principal(&request.author),
        |identity| identity.principal.clone(),
    );
    crate::AuthorIdentity::validate_credentials(&principal, "claim_principal")?;
    let lock = acquire_lock(
        pm_root,
        &request.id,
        &request.author,
        &settings,
        request.force,
        lock_wait_budget(
            std::env::var("PM_LOCK_WAIT_MS").ok().as_deref(),
            settings.locks.wait_ms,
        ),
    )
    .map_err(|error| match error {
        PmRustError::LockConflict { .. } => ownership_refusal(
            format!("Item {} is locked", request.id),
            serde_json::json!({"code":"lock_conflict"}),
        ),
        other => other,
    })?;
    let (item_path, history_path, before) = recover_fenced_item(
        pm_root,
        "update",
        &request.id,
        &lock,
        settings.locks.ttl_seconds,
    )?;
    #[cfg(test)]
    tests::after_item_read();
    let owner = ownership_text(&before, "assignee");
    let held_principal = ownership_text(&before, "claim_principal");
    let held_principal = if held_principal.trim().is_empty() {
        owner.trim()
    } else {
        held_principal.trim()
    };
    if !start
        && !owner.trim().is_empty()
        && held_principal != principal
        && claim_activity::ended_by_close(&history_path, &principal)
    {
        let id = &request.id;
        let holder = crate::AuthorIdentity::redact_credentials(owner.trim());
        return Err(owner_conflict(
            Some(&owner),
            format!(
                "A close of {id} already ended your claim, and {holder} has claimed it since; --pause cannot move or release another holder's claim."
            ),
            serde_json::json!({"code":"release_claim_ended_by_close","item_id":id,"claimed_by":holder,"claimed_at":null,"claim_source":"unknown",
                "required":format!("Only the current holder ({holder}) can release or hand off {id}."),
                "why":"A close ends its holder's claim, so that holder's later release must not change work another principal claimed after it.",
                "next_steps":[format!("Ask {holder} to release or hand off {id}."), "Take the item first with a coordinated pm claim --force as the same author only when that takeover is approved."]
            }),
        ));
    }
    if !owner.trim().is_empty()
        && held_principal != principal
        && !request.force
        && settings.governance.policy() == "strict"
    {
        return Err(owner_conflict(
            Some(&owner),
            format!(
                "Item {} is assigned to {}. Use --force to override.",
                request.id,
                crate::AuthorIdentity::redact_credentials(owner.trim())
            ),
            serde_json::json!({"code":"ownership_conflict"}),
        ));
    }
    let ownership_warning = if !owner.trim().is_empty()
        && held_principal != principal
        && !request.force
        && settings.governance.policy() == "warn"
    {
        Some(format!(
            "ownership_warning:assignee_conflict:{}:{}",
            request.id,
            crate::AuthorIdentity::redact_credentials(owner.trim())
        ))
    } else {
        None
    };
    let phase = if start {
        crate::lifecycle_admission::Phase::Start
    } else {
        crate::lifecycle_admission::Phase::Pause
    };
    let registry = crate::list_registry::Lifecycle::load(pm_root)?;
    // The history says what an ended item held while it was active.
    let ended = if registry.terminal(&before.metadata.status) {
        let history = crate::orientation::records_at(pm_root, &request.id)?;
        Some(ended_state::before_end(&history, &registry))
    } else {
        None
    };
    let mut admission = crate::lifecycle_admission::admit_lifecycle_transition(
        pm_root, request, &before, phase, false, &registry,
    )?;
    let status = admission.status.as_str();
    let mut document = before.clone();
    let mut changed = usize::from(document.metadata.status != status);
    if let Some(earlier) = ended {
        let returned = ended_state::return_to_work(&mut document, earlier).report(&document);
        changed += returned.changed;
        admission.warnings.extend(returned.warnings);
    }
    status.clone_into(&mut document.metadata.status);
    document.metadata.updated_at.clone_from(&timestamp);
    let item = if changed == 0 {
        before
    } else {
        let _gate = fence_item(pm_root, &request.id, &lock, settings.locks.ttl_seconds)?;
        commit_mutation(
            pm_root,
            "update",
            &before,
            document,
            &timestamp,
            &request.author,
            request.provenance_role.as_deref(),
            request.message.as_deref(),
            &item_path,
            &history_path,
        )?
        .item
    };
    let mut receipt = serde_json::json!({"id":item.metadata.id,"status":item.metadata.status,"changed_field_count":changed});
    if let Some(reason) = item.metadata.extra.get("close_reason") {
        receipt["close_reason"] = reason.clone();
    }
    let mut warnings = admission.warnings;
    if let Some(warning) = ownership_warning {
        warnings.push(warning);
    }
    if !warnings.is_empty() {
        receipt["warnings"] = serde_json::json!(warnings);
    }
    Ok(receipt)
}

/// Expresses one durable path relative to the tracker root.
///
/// Callers hand back paths joined to `pm_root`, so stripping succeeds for every
/// real tracker; the fallback keeps foreign absolute paths verbatim instead of
/// panicking when the prefix does not apply.
fn relative_to_tracker(pm_root: &Path, path: &Path) -> PathBuf {
    // `match` instead of `.map_or_else(..)` avoids a per-instantiation closure
    // function the coverage gate counts separately.
    match path.strip_prefix(pm_root) {
        Ok(relative) => relative.to_path_buf(),
        Err(_) => path.to_path_buf(),
    }
}

/// Returns the recorded TTL only for a valid shared lease receipt.
fn recorded_lock_ttl(receipt: &serde_json::Result<Value>) -> Option<u64> {
    receipt
        .as_ref()
        .ok()
        .filter(|_| lock_receipt_warning(receipt).is_none())
        .filter(|entry| {
            entry["created_at"]
                .as_str()
                .is_some_and(|created| OffsetDateTime::parse(created, &Rfc3339).is_ok())
        })
        .and_then(|entry| entry["ttl_seconds"].as_u64())
}

/// Preserves I/O and active-lock failures while explaining expired session locks.
fn session_lock_refusal(
    pm_root: &Path,
    error: PmRustError,
    timestamp: &str,
    ttl_seconds: u64,
) -> PmRustError {
    if !matches!(error, PmRustError::LockConflict { .. }) {
        return error;
    }
    let path = pm_root.join("locks/session-state.lock");
    let receipt = match fs::read(&path) {
        Ok(bytes) => match crate::strict_json::from_str(&String::from_utf8_lossy(&bytes)) {
            // Its owner may still be writing it.
            Err(_) => return error,
            receipt => receipt,
        },
        // A missing receipt means acquisition failed while another writer held
        // the cleanup gate before creating the lease. That is contention to wait
        // out, not an expired incumbent, so the original conflict guidance with
        // its wait-and-retry advice survives instead of stale-lock recovery.
        // A refused read says nothing about the owner either.
        Err(source) if lock_error_is_contention(&path, &source) => return error,
        Err(_) => crate::strict_json::from_str(""),
    };
    let warning = lock_receipt_warning(&receipt);
    let entry = receipt.as_ref().unwrap_or(&Value::Null);
    let ttl = recorded_lock_ttl(&receipt).unwrap_or(ttl_seconds);
    if warning.is_some() || lock_entry_stale(entry, timestamp, ttl) {
        let suffix = warning.map_or_else(String::new, |warning| format!(" ({warning})"));
        close_refusal(
            format!(
                "Item session-state lock is stale{suffix}; rerun with --force when supported for this command"
            ),
            4,
            serde_json::json!({}),
        )
    } else {
        error
    }
}

/// Acquires the derived-state lease using one wall-clock sample per attempt.
fn acquire_session_lock(
    pm_root: &Path,
    ttl_seconds: u64,
    retry: impl FnMut() -> bool,
    now: impl Fn() -> String,
) -> Result<ItemLock, PmRustError> {
    wait_for_lock("session-state", retry, || {
        acquire_lock_attempt(
            pm_root,
            "session-state",
            "session-state",
            ttl_seconds,
            // No caller asks for force here, so an unreadable receipt stays held.
            LockReclaim::Automatic,
            &now(),
        )
    })
    .map_err(|error| session_lock_refusal(pm_root, error, &now(), ttl_seconds))
}

/// Mutates derived session attribution under the shared session-state lock.
pub(crate) fn mutate_session_state(
    pm_root: &Path,
    session_gate_held: bool,
    update: &mut SessionUpdate<'_>,
) -> Result<(), PmRustError> {
    let ttl = default_lock_ttl();
    let lock = if session_gate_held {
        // An ownership commit for the item named session-state already
        // holds exactly this lock and its publication gate.
        None
    } else {
        let wait = lock_wait_budget(std::env::var("PM_LOCK_WAIT_MS").ok().as_deref(), 3000);
        Some(acquire_session_lock(
            pm_root,
            ttl,
            lock_retry(wait),
            now_iso,
        )?)
    };
    let path = pm_root.join("runtime/session.json");
    let mut state = match fs::read_to_string(&path) {
        Ok(text) => crate::strict_json::from_str::<serde_json::Map<String, Value>>(&text).map_err(
            |source| PmRustError::Io {
                path: path.clone(),
                source: std::io::Error::new(std::io::ErrorKind::InvalidData, source),
            },
        )?,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => serde_json::Map::new(),
        Err(source) => return Err(PmRustError::Io { path, source }),
    };
    update(&mut state)?;
    let contents = crate::stringify_json(&Value::Object(state), false);
    replace_with(&path, &contents, |temporary, path| match lock {
        Some(lock) => publish_session_state(pm_root, lock, ttl, temporary, path),
        None => install_session_state(temporary, path),
    })
}

/// Identifies a session snapshot that could not be published under its lease.
pub(crate) const SESSION_PUBLICATION_CONFLICT: &str = "session_attribution_publication_conflict";
/// Identifies an installed session snapshot whose parent directory could not be synced.
#[cfg(unix)]
pub(crate) const SESSION_DURABILITY_UNKNOWN: &str = "session_attribution_durability_unknown";

/// Fences a prepared snapshot with the same gate used to replace stale session leases.
fn publish_session_state(
    pm_root: &Path,
    lock: ItemLock,
    ttl: u64,
    temporary: &Path,
    path: &Path,
) -> Result<(), PmRustError> {
    let locks = pm_root.join("locks");
    #[cfg(test)]
    let _test_gate = tests::hold_session_publication_gate(&locks, ttl);
    #[cfg(test)]
    tests::replace_session_lease_before_publication(&lock.path);
    // A competing lease check can briefly hold this gate even while our lease is current.
    let gate = match wait_for_lock("session-state", publication_retry(250), || {
        let attempt = acquire_cleanup_gate(&locks, "session-state", ttl);
        #[cfg(test)]
        if matches!(attempt, Err(PmRustError::LockConflict { .. })) {
            tests::release_session_publication_gate();
        }
        attempt
    }) {
        Ok(gate) => gate,
        Err(PmRustError::LockConflict { .. }) => {
            return Err(close_refusal(
                "Session attribution was not published because the cleanup gate is busy".to_owned(),
                4,
                serde_json::json!({"code":SESSION_PUBLICATION_CONFLICT}),
            ));
        }
        Err(error) => return Err(error),
    };
    let result = if ownership_lock_stale(&lock.raw, &now_iso(), ttl)
        || fs::read_to_string(&lock.path).as_deref().ok() != Some(lock.raw.as_str())
    {
        Err(close_refusal(
            "Session attribution was not published because the session-state lease expired or was replaced before publication".to_owned(),
            4,
            serde_json::json!({"code":SESSION_PUBLICATION_CONFLICT}),
        ))
    } else {
        install_session_state(temporary, path)
    };
    // Keep the owner receipt until the gate is gone so a crash leaves a
    // receipt that the next writer can reclaim through dead-owner recovery.
    drop(gate);
    drop(lock);
    result
}

/// Installs the session snapshot while the caller holds its publication gate.
fn install_session_state(temporary: &Path, path: &Path) -> Result<(), PmRustError> {
    #[cfg(unix)]
    {
        rename_replacement(temporary, path).and_then(|()| {
            sync_replacement(path).map_err(|error| {
                close_refusal(
                    format!(
                        "Session attribution was renamed, but its durability is unknown: {error}"
                    ),
                    4,
                    serde_json::json!({"code":SESSION_DURABILITY_UNKNOWN}),
                )
            })
        })
    }
    #[cfg(not(unix))]
    {
        rename_replacement(temporary, path)
    }
}

/// Journals, writes, and records one completed in-place mutation.
#[allow(clippy::too_many_arguments)]
fn commit_mutation(
    pm_root: &Path,
    operation: &'static str,
    before_document: &ItemDocument,
    document: ItemDocument,
    timestamp: &str,
    author: &str,
    provenance_role: Option<&str>,
    message: Option<&str>,
    item_path: &Path,
    history_path: &Path,
) -> Result<MutationResult, PmRustError> {
    commit_mutation_with_context(
        pm_root,
        operation,
        before_document,
        document,
        timestamp,
        author,
        provenance_role,
        message,
        item_path,
        history_path,
        None,
    )
}

/// Publishes item and history bytes with resolved immutable event context.
#[allow(clippy::too_many_arguments)]
fn commit_mutation_with_context(
    pm_root: &Path,
    operation: &'static str,
    before_document: &ItemDocument,
    document: ItemDocument,
    timestamp: &str,
    author: &str,
    provenance_role: Option<&str>,
    message: Option<&str>,
    item_path: &Path,
    history_path: &Path,
    context: Option<Value>,
) -> Result<MutationResult, PmRustError> {
    let separator = history_append_separator(pm_root, history_path, &document.metadata.id, false)?;
    canonical_item_bytes(&document).and_then(|item_bytes| {
        let before_ordered = OrderedDocument::from_document(before_document);
        let after_ordered = OrderedDocument::from_document(&document);
        let before_hash = history::document_hash(&before_ordered);
        let after_hash = history::document_hash(&after_ordered);
        let patch = history::history_patch(&before_ordered, &after_ordered);
        let mut entry = history::history_entry(
            timestamp,
            author,
            if operation == "comment" {
                "comment_add"
            } else {
                operation
            },
            provenance_role,
            patch,
            before_hash.clone(),
            after_hash.clone(),
            message,
        );
        if let Some(context) = context {
            let mut merged = context;
            for (key, value) in entry
                .context
                .take()
                .as_ref()
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                merged[key] = value.clone();
            }
            entry.context = Some(merged);
            entry.record_hash.clear();
            let canonical = serde_json::to_value(&entry).unwrap_or_default();
            let mut serialized = String::new();
            history::stable_json(&canonical, &mut serialized);
            entry.record_hash = history::sha256_digest(serialized.as_bytes());
        }
        let history_bytes = history::history_line(&entry);
        let journal = MutationJournal {
            version: 1,
            id: document.metadata.id.clone(),
            item_type: document.metadata.item_type.clone(),
            item_bytes: item_bytes.clone(),
            history_bytes: history_bytes.clone(),
            before_item_hash: before_hash,
        };
        let journal_path = pm_root
            .join("runtime/transactions")
            .join(format!("{operation}-{}.json", document.metadata.id));
        let journal_bytes = format!(
            "{}\n",
            // This concrete structure has no fallible custom serializers.
            serde_json::to_string_pretty(&journal).unwrap_or_default()
        );
        let result = MutationResult {
            update_changed_field_count: if operation == "update" {
                entry
                    .patch
                    .iter()
                    .filter_map(|change| revision::patch_field(&change.path))
                    .filter(|field| *field != "updated_at")
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
            } else {
                0
            },
            close_receipt: None,
            close_changed_fields: Vec::new(),
            warnings: Vec::new(),
            released_claim: None,
            item: document,
            item_path: relative_to_tracker(pm_root, item_path),
            history_path: relative_to_tracker(pm_root, history_path),
            after_hash,
        };
        atomic_write(&journal_path, &journal_bytes)
            .and_then(|()| atomic_replace(item_path, &item_bytes))
            .and_then(|()| append_history_line(history_path, separator, history_bytes.as_bytes()))
            .and_then(|()| remove_file(&journal_path))
            .map(|()| result)
    })
}

type SessionUpdate<'a> =
    dyn FnMut(&mut serde_json::Map<String, Value>) -> Result<(), PmRustError> + 'a;

#[cfg(test)]
#[path = "../tests/support/mutation_unit.rs"]
mod tests;
