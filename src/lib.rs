//! Rust-native readers and mutation writers for canonical `pm` workspaces.
//!
//! The crate exposes deterministic read operations plus explicit-ID create,
//! field-update, comment-append, and close transactions, each backed by
//! per-item locking with a wait budget, durable journaling, recovery, and
//! canonical `item_hash_version: 3` history compatible with the published
//! `pm` 2026.12.27 release. Merge operations remain gated on differential
//! conformance evidence.

pub mod admission;
mod assurance;
pub mod changes;
#[doc(hidden)]
pub mod cli;
mod collation;
mod collections;
mod command_line;
pub mod discovery;
mod error;
mod history;
mod history_output;
mod identity_probes;
#[doc(hidden)]
pub mod invocation;
mod item;
mod json_output;
mod lifecycle_admission;
mod list;
mod list_intent;
mod list_registry;
mod lock_owner;
mod mutation;
pub mod native_adapter;
mod orientation;
mod orientation_context;
mod orientation_deps;
mod ownership;
mod pagination;
mod query_cost;
mod read_output;
mod read_projection;
mod read_session;
#[doc(hidden)]
pub mod refusal;
mod search;
mod selection;
mod settings;
pub mod strict_json;
mod toon_input;
mod toon_output;
mod workspace;

#[doc(hidden)]
pub use collation::split_tag_csv;
pub use collections::CollectionOptions;
pub use command_line::{
    exact_recovery_arg, parse_command_args, parse_recovery_command, pm_path_args,
    quote_command_arg, record_attempted_command, render_pm_command, render_pm_rust_command,
    replay_command,
};
pub use error::PmRustError;
pub use history::canonical_metadata_pairs;
pub use item::{ItemDocument, ItemMetadata, ItemSummary};
pub use json_output::{ListOutput, stringify_json, write_pretty_json};
pub use list::ListOptions;
pub use mutation::{
    CloseFields, CloseItem, CommentItem, CreateItem, CreateResult, MutationResult, OwnershipItem,
    OwnershipResult, UpdateItem, UpdateOptions, default_priority, default_status,
    reject_future_timestamp, validate_timestamp,
};
pub use mutation::{normalize_mutation_settings, now_iso as current_timestamp};
pub use orientation::{ContextOptions, DepsOptions, HistoryOptions};
pub use ownership::{
    AuthorIdentity, OwnershipOptions, SelectionOptions, partial_failure as completed_step_failure,
};
pub use search::SearchOptions;
pub use toon_input::parse_toon;
pub use toon_output::stringify_toon;
pub use workspace::{ItemFilter, ListResult, Workspace};

/// Published canonical `pm` release used by this compatibility slice.
pub const COMPATIBLE_PM_VERSION: &str = "2026.12.27";

pub use read_session::{
    ReadSession, ReadSessionLimits, SessionCancellation, SessionPage, SessionReceipt,
    SessionRefusal,
};

pub use query_cost::{QueryCost, QueryCostRefusal, QueryCostRequest, QueryProjection, WorkBound};

#[cfg(test)]
#[path = "../tests/support/process_environment.rs"]
mod test_process_environment;

#[cfg(all(test, any(unix, windows)))]
#[path = "../tests/support/native_path.rs"]
mod test_native_path;

#[cfg(test)]
#[allow(dead_code)]
#[path = "../tests/support/published_cli.rs"]
mod published_cli;

#[cfg(test)]
#[path = "../tests/support/advice_corpus.rs"]
mod test_advice_corpus;

#[cfg(test)]
#[path = "../tests/support/depth.rs"]
mod test_depth;

#[cfg(all(test, windows))]
#[path = "../tests/support/windows_fs.rs"]
mod windows_fs;

#[cfg(all(test, any(unix, windows)))]
#[path = "../tests/support/links.rs"]
mod test_links;
