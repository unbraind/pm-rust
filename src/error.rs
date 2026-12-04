//! Typed failure contracts for workspace discovery and item reads.

use std::io;
use std::path::PathBuf;

/// Failures returned by the Rust-native read surface.
#[derive(Debug, thiserror::Error)]
pub enum PmRustError {
    /// A rendered integrity report failed the requested strict exit gate.
    #[error("history verification failed")]
    HistoryVerificationFailed,
    /// The pinned TOON codec refuses a split UTF-16 surrogate during budgeting.
    #[error("{detail}")]
    ToonEncoding {
        /// Exact published encoding failure without an error envelope.
        detail: String,
    },
    /// Published command failure with a preserved exit code and recovery context.
    #[error("{detail}")]
    CommandRefusal {
        /// Published human-readable refusal.
        detail: String,
        /// Published process exit code.
        exit_code: u8,
        /// Structured command guidance.
        context: serde_json::Value,
    },
    /// Ownership test-and-set or strict ownership policy refused a mutation.
    #[error("{detail}")]
    OwnershipRefusal {
        /// Published human-readable refusal.
        detail: String,
        /// Published structured guidance fields.
        context: serde_json::Value,
    },
    /// The requested output budget cannot fit mandatory receipts and one row.
    #[error("requested output budget is infeasible")]
    OutputBudgetExceeded,
    /// A producer or output continuation violates its published cursor contract.
    #[error("{detail}")]
    ReadCursor {
        /// Published machine-readable error code.
        code: &'static str,
        /// Published refusal explanation.
        detail: String,
    },
    /// A query requests behavior outside the supported native read slice.
    #[error("invalid read request: {reason}")]
    InvalidReadRequest {
        /// Explanation suitable for CLI diagnostics.
        reason: String,
    },
    /// A filesystem operation failed at a known path.
    #[error("filesystem operation failed at {path}: {source}")]
    Io {
        /// Path involved in the failed operation.
        path: PathBuf,
        /// Original operating-system error.
        source: io::Error,
    },
    /// No `.agents/pm/settings.json` marker exists at or above the start path.
    #[error("no pm tracker found from {start}")]
    TrackerNotFound {
        /// Discovery path supplied by the caller.
        start: PathBuf,
    },
    /// A TOON item could not be decoded or violated required core metadata.
    #[error("invalid pm item document at {path}: {reason}")]
    InvalidItemDocument {
        /// Item path that failed validation.
        path: PathBuf,
        /// Stable human-readable validation reason.
        reason: String,
    },
    /// Two stored item documents declare the same stable identifier.
    #[error("duplicate pm item id {id} in {first} and {second}")]
    DuplicateItemId {
        /// Colliding stable item identifier.
        id: String,
        /// First path carrying the identifier.
        first: PathBuf,
        /// Second path carrying the identifier.
        second: PathBuf,
    },
    /// No stored item matches an exact identifier.
    #[error("pm item not found: {id}")]
    ItemNotFound {
        /// Requested stable item identifier.
        id: String,
    },
    /// A requested write does not satisfy the deliberately narrow mutation contract.
    #[error("invalid create request: {reason}")]
    InvalidCreateRequest {
        /// Stable explanation suitable for CLI diagnostics.
        reason: String,
    },
    /// An in-place mutation does not satisfy its validation contract.
    #[error("invalid mutation request: {reason}")]
    InvalidMutationRequest {
        /// Stable explanation suitable for CLI diagnostics.
        reason: String,
    },
    /// A proposed mutation identity contains URL userinfo.
    #[error(
        "{identity_source} must not carry URL credentials: an identity is a name, never a credential."
    )]
    IdentityCredentials {
        /// Name of the input channel, without the rejected value.
        identity_source: &'static str,
    },
    /// A validated native item could not be encoded as canonical TOON.
    #[error("could not encode canonical pm item: {reason}")]
    ItemEncoding {
        /// Encoder or normalization failure retaining the original diagnostic.
        reason: String,
    },
    /// Another process owns the per-item mutation lock.
    #[error("pm item {id} is locked by another writer")]
    LockConflict {
        /// Stable item identifier whose lock could not be acquired.
        id: String,
    },
    /// A create would overwrite an existing item or history stream.
    #[error("pm item already exists: {id}")]
    ItemAlreadyExists {
        /// Stable item identifier that already has durable state.
        id: String,
    },
    /// Durable recovery found bytes that do not belong to its journal.
    ///
    /// The message is deliberately neutral about the transaction kind: this
    /// variant is returned by create recovery and by update, comment and close
    /// recovery alike, and naming one of them made the other three report a
    /// transaction they were not.
    #[error("transaction recovery conflict for {id}: {reason}")]
    RecoveryConflict {
        /// Stable item identifier whose transaction cannot be recovered automatically.
        id: String,
        /// Stable explanation of the conflicting durable state.
        reason: String,
    },
}

impl PmRustError {
    pub(crate) fn with_settings_fallback(mut self, fallback: bool) -> Self {
        if fallback && let Self::CommandRefusal { context, .. } = &mut self {
            context["warnings"] = serde_json::json!(["settings_read_invalid_schema"]);
            context["warning_details"] = serde_json::json!([{
                "code": "settings_read_invalid_schema",
                "message": crate::json_output::SETTINGS_FALLBACK_WARNING,
            }]);
        }
        self
    }

    /// Returns the settings fallback warning independently of the original refusal.
    #[must_use]
    pub fn settings_warning(&self) -> Option<&'static str> {
        match self {
            Self::CommandRefusal { context, .. }
                if context["warnings"].as_array().is_some_and(|warnings| {
                    warnings
                        .iter()
                        .any(|warning| warning == "settings_read_invalid_schema")
                }) =>
            {
                Some(crate::json_output::SETTINGS_FALLBACK_WARNING)
            }
            _ => None,
        }
    }
}
