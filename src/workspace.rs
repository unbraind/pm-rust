//! Deterministic workspace discovery and read-only item queries.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::item::decode_item;
use crate::mutation::{close_item, comment_item, create_item, update_item};
use crate::{
    CloseItem, CommentItem, CreateItem, CreateResult, ItemDocument, ItemSummary, MutationResult,
    OwnershipItem, OwnershipResult, PmRustError, UpdateItem,
};

/// Folders of a tracker root that never hold its items.
const NON_ITEM_DIRECTORIES: [&str; 6] = [
    "extensions",
    "history",
    "locks",
    "runtime",
    "schema",
    "search",
];

/// Whether a folder stays out of item reads. A tracker created directly in a project folder
/// can reach `.git` and the trackers in `.agents` at any depth, for example in a Git worktree.
/// Some filesystems find these two names in any letter case.
pub(crate) fn outside_items(name: &std::ffi::OsStr, at_root: bool) -> bool {
    let name = name.to_string_lossy();
    [".agents", ".git"]
        .iter()
        .any(|folder| name.eq_ignore_ascii_case(folder))
        || (at_root && NON_ITEM_DIRECTORIES.contains(&name.as_ref()))
}

/// One owned file source or its authoritative filesystem refusal.
type ItemSource = Result<(PathBuf, String), PmRustError>;

/// Exact filters supported by the first read-only list contract.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ItemFilter {
    /// Exact lifecycle state to retain.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Exact runtime item type to retain, compared case-insensitively.
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub item_type: Option<String>,
    /// Exact stable item identifier to retain.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

impl ItemFilter {
    /// Reports whether a document satisfies every configured exact filter.
    fn matches(&self, document: &ItemDocument) -> bool {
        self.status
            .as_ref()
            .is_none_or(|status| document.metadata.status == *status)
            && self
                .item_type
                .as_ref()
                .is_none_or(|item_type| document.metadata.item_type.eq_ignore_ascii_case(item_type))
            && self
                .id
                .as_ref()
                .is_none_or(|id| document.metadata.id == *id)
    }
}

/// Stable collection envelope returned by [`Workspace::list`].
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ListResult {
    /// Filtered item projections sorted by stable identifier.
    pub items: Vec<ItemSummary>,
    /// Number of returned items.
    pub count: usize,
    /// Number of valid stored items before filters.
    pub total: usize,
    /// Exact applied filters.
    pub filters: ItemFilter,
}

/// A discovered canonical pm tracker with read-only operations.
#[derive(Clone, Debug)]
pub struct Workspace {
    pm_root: PathBuf,
    query_pm_root: PathBuf,
    query_root_override: Option<PathBuf>,
    /// Reads use private snapshot storage instead of the published path.
    snapshot: bool,
}

/// Two workspaces are equal when they name the same canonical tracker.
///
/// `query_pm_root` keeps the spelling a caller discovered through (needed for
/// Windows query hashing), so it differs for one tracker reached through a
/// symlinked parent or `/tmp` versus `/private/tmp`; it must not split one
/// tracker into two unequal values.
impl PartialEq for Workspace {
    fn eq(&self, other: &Self) -> bool {
        self.pm_root == other.pm_root
    }
}

impl Workspace {
    /// Discovers a canonical tracker at the supplied path or an ancestor.
    ///
    /// A tracker is identified by `.agents/pm/settings.json`. Callers may also
    /// pass the tracker root itself.
    ///
    /// # Errors
    ///
    /// Returns [`PmRustError::Io`] when the supplied path cannot be resolved,
    /// or [`PmRustError::TrackerNotFound`] when no tracker marker exists.
    pub fn discover(start: &Path) -> Result<Self, PmRustError> {
        let supplied = start;
        let mut query_current = lexical_path(supplied)?;
        let mut current = fs::canonicalize(supplied).map_err(|source| PmRustError::Io {
            path: supplied.to_path_buf(),
            source,
        })?;
        if current.is_file() {
            current.pop();
            query_current.pop();
        }
        let discovery_start = current.clone();

        loop {
            if current.join("settings.json").is_file()
                && current.file_name().is_some_and(|name| name == "pm")
                && current
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|name| name == ".agents")
            {
                return Ok(Self::discovered(current, query_current));
            }
            let candidate = current.join(".agents/pm");
            if !candidate.is_symlink() && candidate.join("settings.json").is_file() {
                let lexical = query_current.join(".agents").join("pm");
                return Ok(Self::discovered(candidate, lexical));
            }
            if is_root_layout(&current) {
                return Ok(Self::discovered(current, query_current));
            }
            if !current.pop() {
                return Err(PmRustError::TrackerNotFound {
                    start: discovery_start,
                });
            }
            query_current.pop();
        }
    }

    /// Selects the tracker that an explicit path names: the folder itself, or the
    /// `.agents/pm` folder directly below it. The folders above stay out of it. Like
    /// the published CLI, it folds parent components before it follows any link.
    ///
    /// # Errors
    /// Returns the published refusal when the path holds no tracker, and
    /// [`PmRustError::Io`] when it cannot be made absolute.
    pub fn select(path: &Path) -> Result<Self, PmRustError> {
        let path = lexical_path(path)?;
        if is_root_layout(&path) {
            return Ok(Self::opened(&path));
        }
        Self::discover(&path)
            .ok()
            .filter(|workspace| {
                fs::canonicalize(&path)
                    .is_ok_and(|root| [root.join(".agents/pm"), root].contains(&workspace.pm_root))
            })
            .ok_or_else(|| unusable_root(&path))
    }

    /// Opens a tracker root that was already selected, whatever lies below it.
    pub(crate) fn opened(pm_root: &Path) -> Self {
        let physical = fs::canonicalize(pm_root).unwrap_or_else(|_| pm_root.to_path_buf());
        Self::discovered(physical, pm_root.to_path_buf())
    }

    /// Keeps the lexical spelling only while it names the discovered tracker. A
    /// link that changes the directory depth ends the lexical walk elsewhere.
    fn discovered(pm_root: PathBuf, lexical: PathBuf) -> Self {
        let same = |path: &Path| fs::canonicalize(path).ok();
        let named = same(&lexical).is_some_and(|path| Some(path) == same(&pm_root));
        Self {
            query_pm_root: if named { lexical } else { pm_root.clone() },
            pm_root,
            query_root_override: None,
            snapshot: false,
        }
    }

    /// Discovers the tracker with the published cursor identity for this invocation.
    ///
    /// # Errors
    /// Returns the same discovery errors as [Self::discover].
    #[doc(hidden)]
    pub fn discover_for_query(start: &Path, explicit: bool) -> Result<Self, PmRustError> {
        let mut workspace = if explicit {
            Self::select(start)?
        } else {
            let start = follow_links(start).map_err(|source| PmRustError::Io {
                path: start.to_path_buf(),
                source,
            })?;
            Self::discover(&start)?
        };
        workspace.query_root_override = Some(workspace.query_pm_root.clone());
        Ok(workspace)
    }

    /// Rebinds private snapshot storage while retaining published cursor identity.
    pub(crate) fn with_read_snapshot(&self, pm_root: PathBuf) -> Self {
        Self {
            pm_root,
            query_pm_root: self.query_pm_root.clone(),
            query_root_override: Some(self.query_pm_root().to_path_buf()),
            snapshot: true,
        }
    }

    /// Simulates snapshot recovery from a native source name independent of the test filesystem.
    #[cfg(all(test, any(unix, windows)))]
    pub(crate) fn with_test_query_root(mut self, query_root: PathBuf) -> Self {
        self.query_root_override = Some(query_root);
        self.snapshot = true;
        self
    }

    /// Returns the canonical tracker root.
    #[must_use]
    pub fn pm_root(&self) -> &Path {
        &self.pm_root
    }

    /// Returns the platform's working-directory spelling for published query hashes.
    pub(crate) fn query_pm_root(&self) -> &Path {
        self.query_root_override
            .as_deref()
            .unwrap_or_else(|| query_root_path(&self.query_pm_root, &self.pm_root, cfg!(windows)))
    }

    /// Selects snapshot storage or the ordinary published read path. The cursor
    /// spelling never changes where files are read.
    pub(crate) fn read_pm_root(&self) -> &Path {
        if self.snapshot {
            &self.pm_root
        } else {
            query_root_path(&self.query_pm_root, &self.pm_root, cfg!(windows))
        }
    }

    /// Reads and validates every stored TOON item, sorted by identifier.
    ///
    /// # Errors
    ///
    /// Returns a typed filesystem, document-validation, or duplicate-id error.
    #[cfg(not(test))]
    pub fn read_items(&self) -> Result<Vec<ItemDocument>, PmRustError> {
        self.read_items_impl()
    }

    /// Implements the corpus reader identically for ordinary and observed test calls.
    pub(crate) fn read_items_impl(&self) -> Result<Vec<ItemDocument>, PmRustError> {
        let paths = self.item_paths()?;

        let mut by_id: BTreeMap<String, (PathBuf, ItemDocument)> = BTreeMap::new();
        for path in paths {
            let document = read_item(&path)?;
            if let Some((first, _)) = by_id.get(&document.metadata.id) {
                return Err(PmRustError::DuplicateItemId {
                    id: document.metadata.id,
                    first: first.clone(),
                    second: path,
                });
            }
            by_id.insert(document.metadata.id.clone(), (path, document));
        }
        #[cfg(test)]
        crate::ownership::tests::MATERIALIZED_ITEMS
            .with(|count| count.set(count.get() + by_id.len()));
        Ok(by_id.into_values().map(|(_, document)| document).collect())
    }

    /// Validates the full corpus in the original order while retaining only lineage fields.
    ///
    /// Every document uses the full strict decoder. Unlike `read_items`, this
    /// boundary drops comments, bodies and test payloads before opening the next
    /// item. An admitted start can omit unverifiable documents after its blocker check;
    /// ordinary ownership retains strict corpus validation and duplicate IDs still refuse.
    pub(crate) fn read_parent_index(
        &self,
        admitted_start: bool,
    ) -> Result<BTreeMap<String, Option<String>>, PmRustError> {
        #[cfg(test)]
        crate::ownership::tests::READ_ITEMS_SCANS.with(|count| count.set(count.get() + 1));
        let mut by_id: BTreeMap<String, (PathBuf, Option<String>)> = BTreeMap::new();
        let mut ambiguous = std::collections::BTreeSet::new();
        for path in self.item_paths()? {
            // The locked mutation has already validated its target. Unreadable unrelated
            // documents cannot invalidate the published warning/force blocker bypass.
            let document = match read_item(&path) {
                Ok(document) => document,
                Err(PmRustError::InvalidItemDocument { .. }) if admitted_start => continue,
                Err(PmRustError::Io { source, .. })
                    if admitted_start && source.kind() == std::io::ErrorKind::InvalidData =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            };
            if ambiguous.contains(&document.metadata.id) {
                continue;
            }
            if let Some((first, _)) = by_id.get(&document.metadata.id) {
                if admitted_start {
                    by_id.remove(&document.metadata.id);
                    ambiguous.insert(document.metadata.id);
                    continue;
                }
                return Err(PmRustError::DuplicateItemId {
                    id: document.metadata.id,
                    first: first.clone(),
                    second: path,
                });
            }
            by_id.insert(document.metadata.id, (path, document.metadata.parent));
        }
        Ok(by_id
            .into_iter()
            .map(|(id, (_, parent))| (id, parent))
            .collect())
    }

    /// Lists actual regular item paths without opening or decoding item contents.
    pub(crate) fn item_paths(&self) -> Result<Vec<PathBuf>, PmRustError> {
        let mut paths = Vec::new();
        for entry in read_directory(&self.pm_root)? {
            let entry_path = entry.path();
            if entry_path.is_symlink()
                || !entry_path.is_dir()
                || outside_items(&entry.file_name(), true)
            {
                continue;
            }
            collect_toon_paths(&entry_path, &mut paths)?;
        }
        paths.sort();

        Ok(paths)
    }

    /// Lists regular filenames, optionally selecting one ID, without per-item metadata calls.
    fn lookup_paths(&self, id: Option<&str>) -> Result<Vec<PathBuf>, PmRustError> {
        let mut found = Vec::new();
        for (path, kind) in listing_entries(&self.pm_root)? {
            if kind.is_dir() && !outside_items(path.file_name().unwrap_or_default(), true) {
                collect_lookup_paths(&path, id, &mut found)?;
            }
        }
        found.sort();
        Ok(found)
    }

    /// Streams one decoded projection at a time in deterministic path order.
    pub(crate) fn stream_items(
        &self,
        projection: crate::read_projection::Projection,
    ) -> Result<impl Iterator<Item = Result<ItemDocument, PmRustError>>, PmRustError> {
        let mut seen = BTreeMap::new();
        #[cfg(any(windows, target_os = "macos"))]
        {
            #[cfg(test)]
            crate::ownership::tests::READ_ITEMS_SCANS.with(|count| count.set(count.get() + 1));
            let mut paths = self.lookup_paths(None)?;
            paths.sort_by(|a, b| a.file_stem().cmp(&b.file_stem()).then_with(|| a.cmp(b)));
            let batches: Vec<_> = paths.chunks(256).map(<[PathBuf]>::to_vec).collect();
            Ok(batches
                .into_iter()
                .flat_map(move |batch| {
                    read_parallel_batch(&batch, |path| {
                        let document = read_item_text(path).and_then(|content| {
                            crate::read_projection::decode(path, &content, projection)
                        });
                        (path.to_path_buf(), document)
                    })
                })
                .map(move |(path, document)| {
                    let document = document?;
                    if let Some(first) = seen.insert(document.metadata.id.clone(), path.clone()) {
                        return Err(PmRustError::DuplicateItemId {
                            id: document.metadata.id,
                            first,
                            second: path,
                        });
                    }
                    Ok(document)
                }))
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            Ok(self.item_sources()?.map(move |source| {
                let (path, content) = source?;
                decode_unique(&path, &content, projection, &mut seen)
            }))
        }
    }

    /// Opens sources one at a time, allowing metadata filters before payload decoding.
    pub(crate) fn item_sources(&self) -> Result<impl Iterator<Item = ItemSource>, PmRustError> {
        #[cfg(test)]
        crate::ownership::tests::READ_ITEMS_SCANS.with(|count| count.set(count.get() + 1));
        let mut paths = self.lookup_paths(None)?;
        paths.sort_by(|a, b| a.file_stem().cmp(&b.file_stem()).then_with(|| a.cmp(b)));
        #[cfg(any(windows, target_os = "macos"))]
        {
            // Bound both raw-content memory and thread creation. Decoding remains
            // ordered on the caller, preserving first-error and cursor semantics.
            let batches: Vec<_> = paths.chunks(256).map(<[PathBuf]>::to_vec).collect();
            Ok(batches.into_iter().flat_map(|batch| {
                read_parallel_batch(&batch, |path| {
                    read_item_text(path).map(|content| (path.to_path_buf(), content))
                })
            }))
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            Ok(paths.into_iter().map(|path| {
                let content = read_item_text(&path)?;
                Ok((path, content))
            }))
        }
    }

    /// Lists stable item projections using exact filters.
    ///
    /// # Errors
    ///
    /// Returns any error produced while reading and validating stored items.
    pub fn list(&self, filters: ItemFilter) -> Result<ListResult, PmRustError> {
        let mut total = 0;
        let mut items = Vec::new();
        for document in self.stream_items(crate::read_projection::Projection::Summary)? {
            let document = document?;
            total += 1;
            if filters.matches(&document) {
                items.push(ItemSummary::from(&document));
            }
        }
        items.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(ListResult {
            count: items.len(),
            items,
            total,
            filters,
        })
    }

    /// Returns the published PM CLI 2026.10.2 unbounded-list JSON envelope.
    ///
    /// Uses the tracker lifecycle registry, with built-in roles as defaults.
    /// Default reads exclude terminal items and project id/status/type/title;
    /// `all` or status `all` includes them and projects complete metadata.
    /// Ordering is terminal-last, priority ascending, update time descending,
    /// then canonical lowercase ASCII ID. The caller supplies the read clock.
    /// Pagination, runtime registries, hooks and output budgeting are outside
    /// this slice. Existing [`Self::list`] retains its native contract.
    ///
    /// # Errors
    ///
    /// Fails closed on stored-item read errors, unsupported CSV filters, or
    /// combining `all` with an explicit status filter.
    pub fn list_unbounded(
        &self,
        filters: &ItemFilter,
        all: bool,
        now: &str,
    ) -> Result<serde_json::Value, PmRustError> {
        crate::list::read_unbounded(self, filters, all, false, now)
    }

    /// Returns complete item metadata with the same unbounded list selection.
    ///
    /// Restores fields omitted by [`Self::list_unbounded`] without including
    /// terminal items unless `all` or an explicit status requests them. The
    /// caller supplies the read clock; ordering and filtering are unchanged.
    ///
    /// # Errors
    ///
    /// Fails closed on stored-item read errors, unsupported CSV filters, or
    /// combining `all` with an explicit status filter.
    pub fn list_unbounded_full(
        &self,
        filters: &ItemFilter,
        all: bool,
        now: &str,
    ) -> Result<serde_json::Value, PmRustError> {
        crate::list::read_unbounded(self, filters, all, true, now)
    }

    /// Returns the published list envelope with paging and bounded output receipts.
    ///
    /// Cursors bind the resolved tracker root and selection. Producer cursors
    /// follow item identity; output cursors additionally bind the row snapshot.
    /// The caller supplies the read clock, which does not bind either cursor.
    /// Serialize the returned [`crate::ListOutput`] itself to preserve escaped
    /// UTF-16 cuts. Its immutable JSON value view uses U+FFFD for split units.
    ///
    /// # Errors
    ///
    /// Fails on unreadable items, unsupported filters, invalid output controls,
    /// mismatched query cursors, or stale output continuations.
    pub fn list_page(
        &self,
        filters: &ItemFilter,
        options: &crate::ListOptions,
        now: &str,
    ) -> Result<crate::ListOutput, PmRustError> {
        crate::list::read_page(self, filters, options, now)
    }

    /// Reads one item by exact stable identifier.
    ///
    /// # Errors
    ///
    /// Returns an item-read error or [`PmRustError::ItemNotFound`].
    pub fn get(&self, id: &str) -> Result<ItemDocument, PmRustError> {
        let mut found = None;
        for path in self.lookup_paths(Some(id))? {
            if let Some(first) = found {
                return Err(PmRustError::DuplicateItemId {
                    id: id.to_owned(),
                    first,
                    second: path,
                });
            }
            found = Some(path);
        }
        let path = found.ok_or_else(|| PmRustError::ItemNotFound { id: id.to_owned() })?;
        let document = read_item(&path)?;
        crate::item::validate_file_identity(&path, &document)?;
        Ok(document)
    }

    /// Creates one canonical item under a crash-recoverable per-item transaction.
    ///
    /// The first mutation slice deliberately requires an explicit identifier and
    /// supports canonical built-in item folders only. It writes both the TOON
    /// document and its create-history stream without invoking another runtime.
    ///
    /// # Errors
    ///
    /// Returns a typed validation, lock, conflict, recovery, or filesystem
    /// error. Existing item and history bytes are never overwritten.
    pub fn create(&self, request: CreateItem) -> Result<CreateResult, PmRustError> {
        create_item(&self.pm_root, request)
    }

    /// Applies one validated field update to an existing item in place.
    ///
    /// The mutation writes canonical TOON bytes and appends the matching
    /// `update` history record without invoking another runtime.
    ///
    /// # Errors
    ///
    /// Returns a typed validation, lock, conflict, recovery, or filesystem
    /// error. The item must already exist and at least one of `title`,
    /// `description`, `status`, `priority`, `tags` or `body` must be supplied.
    /// Supplying a field is what is required, not changing its value: a request
    /// that sets a field to what it already holds is accepted and writes a
    /// history record, matching the published CLI.
    pub fn update(&self, request: UpdateItem) -> Result<MutationResult, PmRustError> {
        update_item(&self.pm_root, request)
    }

    /// Applies a single update with optional closure evidence and a revision guard.
    ///
    /// # Errors
    ///
    /// Returns update validation and storage errors, or an item revision conflict
    /// if the locked document no longer matches the expected hash.
    pub fn update_with_options(
        &self,
        request: UpdateItem,
        options: &crate::UpdateOptions,
    ) -> Result<MutationResult, PmRustError> {
        crate::mutation::update_item_with_options(&self.pm_root, request, options)
    }

    /// Appends one comment row to an existing item's comment list.
    ///
    /// # Errors
    ///
    /// Returns a typed validation, lock, conflict, recovery, or filesystem
    /// error. The item and the comment text must both exist.
    pub fn comment(&self, request: &CommentItem) -> Result<MutationResult, PmRustError> {
        comment_item(&self.pm_root, request)
    }

    /// Atomically claims an explicit item for an asserted author.
    ///
    /// # Errors
    /// Returns validation, lock, ownership, recovery, or filesystem failures.
    pub fn claim(&self, request: &OwnershipItem) -> Result<OwnershipResult, PmRustError> {
        self.claim_with_options(request, &crate::OwnershipOptions::default())
    }

    /// Releases ownership according to the tracker's ownership policy.
    ///
    /// # Errors
    /// Returns validation, lock, ownership, recovery, or filesystem failures.
    pub fn release(&self, request: &OwnershipItem) -> Result<OwnershipResult, PmRustError> {
        self.release_with_options(request, &crate::OwnershipOptions::default())
    }

    /// Closes one open item with an immutable closing summary.
    ///
    /// # Errors
    ///
    /// Returns a typed validation, lock, conflict, recovery, or filesystem
    /// error. Repeating terminal closure requires an explicit force override.
    pub fn close(&self, request: CloseItem) -> Result<MutationResult, PmRustError> {
        // Recovery hints spell the tracker path as Node does (no verbatim prefix or long-name expansion on Windows).
        close_item(&self.pm_root, self.query_pm_root(), request)
    }
}

/// Reads and projects at most 256 files with four workers in listing order.
///
/// The projection is pure; identity checks and error reporting remain ordered
/// on the caller. Direct get never uses worker prefetch.
#[cfg(any(windows, target_os = "macos"))]
fn read_parallel_batch<T: Send>(batch: &[PathBuf], read: impl Fn(&Path) -> T + Sync) -> Vec<T> {
    let mut groups: [Vec<T>; 4] = std::array::from_fn(|_| Vec::new());
    std::thread::scope(|scope| {
        for (paths, rows) in batch.chunks(64).zip(groups.iter_mut()) {
            let read = &read;
            scope.spawn(move || {
                for path in paths {
                    rows.push(read(path));
                }
            });
        }
    });
    groups.into_iter().flatten().collect()
}

/// Decodes one projection and rejects repeated authoritative identities while streaming.
pub(crate) fn decode_unique(
    path: &Path,
    content: &str,
    projection: crate::read_projection::Projection,
    seen: &mut BTreeMap<String, PathBuf>,
) -> Result<ItemDocument, PmRustError> {
    let document = crate::read_projection::decode(path, content, projection)?;
    if let Some(first) = seen.insert(document.metadata.id.clone(), path.to_path_buf()) {
        return Err(PmRustError::DuplicateItemId {
            id: document.metadata.id,
            first,
            second: path.to_path_buf(),
        });
    }
    Ok(document)
}

/// Opens one authoritative item file, also observing real opens in unit tests.
fn read_item_text(path: &Path) -> Result<String, PmRustError> {
    #[cfg(test)]
    tests::ITEM_OPENS.with(|count| count.set(count.get() + 1));
    fs::read_to_string(path).map_err(|source| PmRustError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// Strictly decodes the complete authoritative file selected by its listing entry.
fn read_item(path: &Path) -> Result<ItemDocument, PmRustError> {
    decode_item(path, &read_item_text(path)?)
}

/// Whether a folder is a tracker root outside `.agents/pm`, as `init` creates it for an
/// explicit path. Only pm's own settings count, because editors use the same file name.
fn is_root_layout(folder: &Path) -> bool {
    fs::read(folder.join("settings.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .is_some_and(|settings| settings["id_prefix"].is_string())
}

/// Makes a path absolute and folds its parent components without reading the disk.
fn lexical_path(path: &Path) -> Result<PathBuf, PmRustError> {
    let resolved = std::path::absolute(path).map_err(|source| PmRustError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(resolved
        .components()
        .fold(PathBuf::new(), |mut root, component| {
            if component == std::path::Component::ParentDir {
                root.pop();
            } else {
                root.push(component.as_os_str());
            }
            root
        }))
}

/// Refuses an explicit path without a tracker with the published diagnostics.
fn unusable_root(root: &Path) -> PmRustError {
    let name = root.to_string_lossy();
    if root.exists() && !root.is_dir() {
        return PmRustError::CommandRefusal {
            detail: format!("Tracker root is not a directory at {name}."),
            exit_code: 2,
            context: serde_json::json!({
                "code": "tracker_root_not_directory",
                "next_steps": ["Pass a tracker directory, usually <workspace>/.agents/pm, rather than a file path."],
            }),
        };
    }
    let (code, missing, step) = if root.exists() {
        (
            "tracker_not_initialized",
            "",
            "Initialize the selected tracker root with the emitted retry.",
        )
    } else {
        (
            "tracker_root_missing",
            " Tracker root does not exist.",
            "Confirm the tracker root path or initialize it with the emitted retry.",
        )
    };
    let mut retry = crate::pm_path_args(&name);
    retry.extend(["init", "--defaults", "--agent-guidance", "skip"].map(str::to_owned));
    PmRustError::CommandRefusal {
        detail: format!("Tracker is not initialized at {name}.{missing} Run pm init first."),
        exit_code: 3,
        context: serde_json::json!({
            "code": code,
            "title": "Tracker is not initialized",
            "required": "Select an existing tracker with --pm-path/PM_PATH, or initialize the default .agents/pm storage.",
            "why": "Most commands require settings in an explicitly selected root, an ancestor root-layout tracker, or the default .agents/pm directory.",
            "examples": ["pm init", "pm init acme"],
            "next_steps": [step],
            "recovery": {"suggested_retry_args": retry},
        }),
    }
}

/// Resolves every link as Node's `realpathSync` does. All other components keep
/// their spelling, so a Windows short name stays short, unlike in `canonicalize`.
fn follow_links(start: &Path) -> io::Result<PathBuf> {
    // Canonicalizing first refuses missing paths and link cycles.
    let absolute =
        std::path::absolute(start).and_then(|path| fs::canonicalize(&path).map(|_| path))?;
    let reversed = |path: &Path| -> Vec<PathBuf> {
        let parts = path.components().rev();
        parts.map(|part| PathBuf::from(part.as_os_str())).collect()
    };
    let mut pending = reversed(&absolute);
    let mut resolved = PathBuf::new();
    while let Some(part) = pending.pop() {
        if part == Path::new("..") {
            resolved.pop();
            continue;
        }
        let next = resolved.join(part);
        // A bare `C:` names the current folder of that drive, which can itself be
        // a link. Only a named component is followed, or the walk never ends.
        if next.file_name().is_some()
            && let Ok(target) = fs::read_link(&next)
        {
            pending.extend(reversed(&target));
        } else {
            resolved = next;
        }
    }
    Ok(resolved)
}

/// Matches Node's working-directory spelling without expanding Windows aliases.
fn query_root_path<'a>(resolved: &'a Path, canonical: &'a Path, lexical: bool) -> &'a Path {
    if lexical { resolved } else { canonical }
}

/// Reads every entry in a directory while retaining the path in typed errors.
pub(crate) fn read_directory(path: &Path) -> Result<Vec<fs::DirEntry>, PmRustError> {
    let entries = fs::read_dir(path).map_err(|source| PmRustError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    collect_directory_entries(path, entries)
}

/// Collects a directory iterator and maps entry failures to the directory path.
fn collect_directory_entries(
    path: &Path,
    entries: impl Iterator<Item = io::Result<fs::DirEntry>>,
) -> Result<Vec<fs::DirEntry>, PmRustError> {
    entries
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| PmRustError::Io {
            path: path.to_path_buf(),
            source,
        })
}

/// Maps directory-entry type failures without replacing them with guessed folders.
fn listing_type(
    path: &Path,
    result: io::Result<fs::FileType>,
) -> Result<fs::FileType, PmRustError> {
    result.map_err(|source| PmRustError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// Captures paths and cached entry types through one fallible listing boundary.
fn listing_entries(path: &Path) -> Result<Vec<(PathBuf, fs::FileType)>, PmRustError> {
    read_directory(path)?
        .into_iter()
        .map(|entry| {
            let path = entry.path();
            listing_type(&path, entry.file_type()).map(|kind| (path, kind))
        })
        .collect()
}

/// Recurses actual type directories, ignoring symbolic links and unrelated filenames.
fn collect_lookup_paths(
    path: &Path,
    id: Option<&str>,
    paths: &mut Vec<PathBuf>,
) -> Result<(), PmRustError> {
    for (entry_path, kind) in listing_entries(path)? {
        if outside_items(entry_path.file_name().unwrap_or_default(), false) {
            continue;
        }
        if kind.is_dir() {
            collect_lookup_paths(&entry_path, id, paths)?;
        } else if kind.is_file()
            && entry_path
                .extension()
                .is_some_and(|extension| extension == "toon")
            && id.is_none_or(|id| entry_path.file_stem().is_some_and(|name| name == id))
        {
            paths.push(entry_path);
        }
    }
    Ok(())
}

/// Recursively collects regular TOON files without following symbolic links.
fn collect_toon_paths(path: &Path, paths: &mut Vec<PathBuf>) -> Result<(), PmRustError> {
    collect_toon_entries(read_directory(path)?, paths)
}

/// Processes a directory snapshot, ignoring entries removed before metadata reads.
fn collect_toon_entries(
    entries: Vec<fs::DirEntry>,
    paths: &mut Vec<PathBuf>,
) -> Result<(), PmRustError> {
    for entry in entries {
        if outside_items(&entry.file_name(), false) {
            continue;
        }
        let entry_path = entry.path();
        let metadata = match entry_path.symlink_metadata() {
            Ok(metadata) => metadata,
            Err(source) if source.kind() == io::ErrorKind::NotFound => continue,
            Err(source) => {
                return Err(PmRustError::Io {
                    path: entry_path,
                    source,
                });
            }
        };
        if metadata.is_dir() {
            collect_toon_paths(&entry_path, paths)?;
        } else if metadata.is_file() && entry_path.extension().is_some_and(|value| value == "toon")
        {
            paths.push(entry_path);
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/support/workspace_unit.rs"]
mod tests;
