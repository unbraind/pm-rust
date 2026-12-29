thread_local! {
    /// Counts real authoritative item opens, including reads through the corpus path.
    pub(super) static ITEM_OPENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

use std::io;
use std::path::{Path, PathBuf};

use super::collect_directory_entries;
use crate::PmRustError;
use crate::test_links::symlink;

/// Parent-only retention keeps full validation, duplicate diagnostics and source order.
#[test]
fn parent_index_matches_full_corpus_refusals() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let tracker = directory.path().join(".agents/pm");
    let tasks = tracker.join("tasks");
    std::fs::create_dir_all(&tasks)?;
    std::fs::write(tracker.join("settings.json"), "{}")?;
    let item = "id: sample-one\ntitle: Example\ntype: Task\nstatus: open\npriority: 1\ncreated_at: date\nupdated_at: date\nparent: sample-parent\nbody: retained\n";
    std::fs::write(tasks.join("sample-one.toon"), item)?;
    let workspace = super::Workspace::discover(directory.path())?;
    assert_eq!(
        workspace.read_parent_index(false)?["sample-one"].as_deref(),
        Some("sample-parent")
    );
    std::fs::write(tasks.join("sample-two.toon"), item)?;
    let full = workspace
        .read_items()
        .err()
        .ok_or("full reader accepted duplicate ID")?;
    let projected = workspace
        .read_parent_index(false)
        .err()
        .ok_or("parent reader accepted duplicate ID")?;
    assert_eq!(full.to_string(), projected.to_string());
    std::fs::write(tasks.join("sample-two.toon"), "invalid full payload")?;
    assert_eq!(
        workspace.read_items().err().map(|error| error.to_string()),
        workspace
            .read_parent_index(false)
            .err()
            .map(|error| error.to_string())
    );
    std::fs::remove_dir_all(&tracker)?;
    assert!(matches!(
        workspace.read_parent_index(false),
        Err(PmRustError::Io { .. })
    ));
    Ok(())
}

#[test]
fn empty_discovery_paths_fail_before_filesystem_reads() -> Result<(), Box<dyn std::error::Error>> {
    let Err(PmRustError::Io { path, source }) = super::Workspace::discover(Path::new("")) else {
        return Err("empty discovery path did not return a typed I/O error".into());
    };
    assert!(path.as_os_str().is_empty());
    assert_eq!(source.kind(), io::ErrorKind::InvalidInput);
    let directory = tempfile::tempdir()?;
    let missing = directory.path().join("missing");
    assert!(matches!(
        super::Workspace::discover(&missing),
        Err(PmRustError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound
    ));
    Ok(())
}

#[test]
fn query_discovery_keeps_resolved_input_spelling() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let tracker = directory.path().join(".agents").join("pm");
    let nested = directory.path().join("src").join("nested");
    std::fs::create_dir_all(&tracker)?;
    std::fs::create_dir_all(&nested)?;
    std::fs::write(tracker.join("settings.json"), "{}")?;
    let file = nested.join("input.txt");
    std::fs::write(&file, "fixture")?;
    let resolved = std::path::absolute(&tracker)?;
    let canonical = std::fs::canonicalize(&tracker)?;
    let expected = if cfg!(windows) {
        resolved
    } else {
        canonical.clone()
    };
    let parent = nested.join("..");
    for start in [directory.path(), &nested, &file, &tracker, &parent] {
        let workspace = super::Workspace::discover(start)?;
        assert_eq!(workspace.query_pm_root(), expected);
        assert_eq!(workspace.pm_root(), canonical);
    }
    Ok(())
}

/// A cursor spelling must name the tracker, and it never changes the read path.
#[test]
fn query_override_names_the_tracker_and_keeps_the_read_path()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let tracker = directory.path().join("work/project/.agents/pm");
    let nested = directory.path().join("work/project/src/nested");
    std::fs::create_dir_all(&tracker)?;
    std::fs::create_dir_all(&nested)?;
    std::fs::write(tracker.join("settings.json"), "{}")?;
    let ordinary = super::Workspace::discover(&nested)?;
    let workspace = super::Workspace::discover_for_query(&nested, false)?;
    assert_eq!(workspace.read_pm_root(), ordinary.read_pm_root());
    assert_eq!(workspace.query_pm_root(), ordinary.query_pm_root());
    // A lexical path that names another folder never reaches the cursor.
    let elsewhere = super::Workspace::discovered(tracker.clone(), nested.clone());
    assert_eq!(elsewhere.query_pm_root(), tracker);
    // The link is less deep than its target, so its lexical ancestors are other folders.
    let link = directory.path().join("link");
    if !symlink(&nested, &link, true)? {
        return Ok(());
    }
    let workspace = super::Workspace::discover(&link)?;
    assert_eq!(workspace.query_pm_root(), workspace.pm_root());
    assert!(super::Workspace::discover_for_query(&link, true).is_err());
    let alias = directory.path().join("alias");
    symlink(directory.path().join("work/project"), &alias, true)?;
    let workspace = super::Workspace::discover_for_query(&alias, true)?;
    assert_eq!(workspace.query_pm_root(), alias.join(".agents/pm"));
    // The tracker folder itself can lie behind a link inside the project.
    let linked = directory.path().join("linked");
    std::fs::create_dir(&linked)?;
    symlink(
        directory.path().join("work/project/.agents"),
        &linked.join(".agents"),
        true,
    )?;
    let other = directory.path().join("other");
    symlink(&linked, &other, true)?;
    let workspace = super::Workspace::discover_for_query(&other, true)?;
    assert_eq!(workspace.query_pm_root(), other.join(".agents/pm"));
    // A search from a folder does not enter a tracker that is itself a link.
    let holder = directory.path().join("holder");
    std::fs::create_dir_all(holder.join(".agents"))?;
    symlink(&tracker, &holder.join(".agents/pm"), true)?;
    let canonical = std::fs::canonicalize(directory.path())?;
    let found = super::Workspace::discover(&holder);
    assert!(!found.is_ok_and(|workspace| workspace.pm_root().starts_with(&canonical)));
    Ok(())
}

/// Implicit discovery follows links and keeps every other component as written.
#[test]
fn followed_links_match_the_published_working_directory() -> Result<(), Box<dyn std::error::Error>>
{
    let directory = tempfile::tempdir()?;
    // A link target is followed too, so the fixture starts from a path without links.
    let base = super::follow_links(directory.path())?;
    assert_eq!(
        std::fs::canonicalize(&base)?,
        std::fs::canonicalize(directory.path())?
    );
    let nested = base.join("project/src");
    std::fs::create_dir_all(&nested)?;
    std::fs::create_dir_all(base.join("project/.agents/pm"))?;
    std::fs::write(base.join("project/.agents/pm/settings.json"), "{}")?;
    assert_eq!(super::follow_links(&nested)?, nested);
    let missing = base.join("missing");
    assert!(matches!(
        super::Workspace::discover_for_query(&missing, false),
        Err(PmRustError::Io { path, source })
            if path == missing && source.kind() == io::ErrorKind::NotFound
    ));
    if symlink(&nested, &base.join("absolute"), true)? {
        symlink("project/../absolute", &base.join("relative"), true)?;
        symlink("loop", &base.join("loop"), true)?;
        for link in ["absolute", "relative"] {
            assert_eq!(super::follow_links(&base.join(link))?, nested, "{link}");
            let workspace = super::Workspace::discover_for_query(&base.join(link), false)?;
            assert_eq!(workspace.query_pm_root(), base.join("project/.agents/pm"));
        }
        assert!(super::follow_links(&base.join("loop")).is_err());
    }
    // Windows folds `..` in a path before it follows a link.
    #[cfg(unix)]
    assert_eq!(
        super::follow_links(&base.join("absolute/.."))?,
        base.join("project")
    );
    Ok(())
}

#[cfg(windows)]
#[test]
fn verbatim_windows_parent_path_reaches_the_component_fold()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let tracker = directory.path().join(".agents/pm");
    let nested = directory.path().join("nested");
    std::fs::create_dir_all(&tracker)?;
    std::fs::create_dir(&nested)?;
    std::fs::write(tracker.join("settings.json"), "{}")?;
    // PathBuf::join normalizes verbatim paths. Append to the OS string so the
    // real parent component survives absolute() and reaches discovery's fold.
    let mut spelling = std::fs::canonicalize(&nested)?.into_os_string();
    spelling.push(r"\..");
    let parent = PathBuf::from(spelling);
    let resolved = std::path::absolute(&parent)?;
    assert!(
        resolved
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    );
    // Win32 refuses the verbatim parent component at canonicalize, after
    // discovery has folded the query spelling. Assert the real refusal.
    let Err(PmRustError::Io { path, source }) = super::Workspace::discover(&parent) else {
        return Err("verbatim parent path must return a typed filesystem refusal".into());
    };
    assert_eq!(path, parent);
    assert_eq!(source.raw_os_error(), Some(123));
    // The same existing path in ordinary spelling resolves successfully.
    let workspace = super::Workspace::discover(&nested.join(".."))?;
    assert_eq!(workspace.pm_root(), std::fs::canonicalize(&tracker)?);
    Ok(())
}

#[test]
fn query_spelling_preserves_windows_aliases_and_unix_physical_roots() {
    let resolved = Path::new("short-name/.agents/pm");
    let canonical = Path::new("expanded-name/.agents/pm");
    assert_eq!(super::query_root_path(resolved, canonical, true), resolved);
    assert_eq!(
        super::query_root_path(resolved, canonical, false),
        canonical
    );
}

#[test]
fn directory_snapshots_skip_removed_entries_symlinks_and_non_toon_files()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let vanished = directory.path().join("vanished.toon");
    let retained = directory.path().join("retained.toon");
    let nested = directory.path().join("nested");
    let child = nested.join("child.toon");
    std::fs::write(&vanished, "removed before metadata")?;
    std::fs::write(&retained, "retained")?;
    std::fs::write(directory.path().join("ignored.txt"), "non-item")?;
    std::fs::create_dir(&nested)?;
    std::fs::write(&child, "nested item")?;
    let linked = directory.path().join("linked.toon");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&retained, &linked)?;
    #[cfg(windows)]
    if let Err(error) = std::os::windows::fs::symlink_file(&retained, &linked) {
        if error.raw_os_error() == Some(1314) && std::env::var_os("CI").is_none() {
            eprintln!("skipping Windows symlink fixture off CI: ERROR_PRIVILEGE_NOT_HELD: {error}");
            return Ok(());
        }
        return Err(error.into());
    }
    let entries = super::read_directory(directory.path())?;
    assert_eq!(entries.len(), 5);
    std::fs::remove_file(&vanished)?;
    assert!(!vanished.is_symlink() && !vanished.is_dir() && !vanished.is_file());
    let mut paths = Vec::new();
    super::collect_toon_entries(entries, &mut paths)?;
    paths.sort();
    let mut listed = Vec::new();
    super::collect_lookup_paths(directory.path(), None, &mut listed)?;
    listed.sort();
    assert_eq!(listed, paths);
    assert_eq!(paths, [child, retained]);
    Ok(())
}

/// An ancestor replaced after enumeration must not hide a listed item's metadata failure.
#[test]
fn directory_snapshots_propagate_item_metadata_errors() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().join(".agents/pm");
    let items = root.join("tasks");
    std::fs::create_dir_all(&items)?;
    std::fs::write(root.join("settings.json"), "{}")?;
    let item = items.join("sample-one.toon");
    std::fs::write(&item, "listed before ancestor replacement")?;
    let entries = super::read_directory(&items)?;
    assert_eq!(entries.len(), 1);
    std::fs::rename(&items, root.join("parked"))?;
    // A real self-referential directory link fails metadata lookup through the
    // ancestor on every platform, including when Unix tests run as root.
    #[cfg(unix)]
    std::os::unix::fs::symlink("tasks", &items)?;
    #[cfg(windows)]
    if let Err(error) = std::os::windows::fs::symlink_dir("tasks", &items) {
        if error.raw_os_error() == Some(1314) && std::env::var_os("CI").is_none() {
            eprintln!("skipping Windows symlink fixture off CI: ERROR_PRIVILEGE_NOT_HELD: {error}");
            return Ok(());
        }
        return Err(error.into());
    }
    let expected = std::fs::symlink_metadata(&item)
        .err()
        .ok_or("metadata must hit the link loop")?;
    assert_ne!(expected.kind(), io::ErrorKind::NotFound);
    let mut paths = Vec::new();
    let result = super::collect_toon_entries(entries, &mut paths);
    // Remove the cycle before checking the refusal so cleanup is deterministic.
    #[cfg(unix)]
    std::fs::remove_file(&items)?;
    #[cfg(windows)]
    std::fs::remove_dir(&items)?;
    let Err(PmRustError::Io { path, source }) = result else {
        return Err("listed item metadata failure was silently skipped".into());
    };
    assert_eq!(path, item);
    assert_eq!(source.kind(), expected.kind());
    assert_eq!(source.raw_os_error(), expected.raw_os_error());
    assert!(paths.is_empty());
    Ok(())
}

#[test]
fn directory_iteration_errors_retain_the_directory_path() -> Result<(), Box<dyn std::error::Error>>
{
    let path = Path::new("tracker/items");
    let entries = std::iter::once(Err(io::Error::other("iteration failed")));
    let Err(PmRustError::Io {
        path: failed,
        source,
    }) = collect_directory_entries(path, entries)
    else {
        return Err("directory iteration error was not propagated".into());
    };
    assert_eq!(failed, PathBuf::from("tracker/items"));
    assert_eq!(source.to_string(), "iteration failed");
    Ok(())
}

#[test]
fn workspace_equality_follows_the_canonical_tracker_not_its_spelling()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let tracker = directory.path().join(".agents").join("pm");
    let nested = directory.path().join("src").join("nested");
    std::fs::create_dir_all(&tracker)?;
    std::fs::create_dir_all(&nested)?;
    std::fs::write(tracker.join("settings.json"), "{}")?;
    // The same tracker reached through a `..` detour keeps a different lexical
    // spelling for query hashing, but it is still the same workspace.
    let direct = super::Workspace::discover(&nested)?;
    let detour = super::Workspace::discover(
        &directory
            .path()
            .join("src")
            .join("..")
            .join("src")
            .join("nested"),
    )?;
    assert_eq!(direct, detour);
    // A symlinked parent is the spelling difference that actually survives
    // discovery (macOS /tmp versus /private/tmp is the everyday case).
    #[cfg(unix)]
    {
        let link = directory.path().join("linked-root");
        std::os::unix::fs::symlink(directory.path(), &link)?;
        let through_link = super::Workspace::discover(&link.join("src").join("nested"))?;
        assert_eq!(direct, through_link);
    }
    let other_directory = tempfile::tempdir()?;
    let other_tracker = other_directory.path().join(".agents").join("pm");
    std::fs::create_dir_all(&other_tracker)?;
    std::fs::write(other_tracker.join("settings.json"), "{}")?;
    assert_ne!(direct, super::Workspace::discover(other_directory.path())?);
    Ok(())
}

/// A cold lookup in a large tracker opens one file, independent of unrelated damage.
#[test]
fn single_item_get_opens_only_the_listed_file() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let tracker = directory.path().join(".agents/pm");
    std::fs::create_dir_all(tracker.join("custom-types/nested"))?;
    std::fs::write(tracker.join("settings.json"), "{}")?;
    for index in 0..3000 {
        let id = format!("sample-{index:04}");
        std::fs::write(
            tracker.join(format!("custom-types/nested/{id}.toon")),
            format!(
                "id: {id}\ntitle: Example\ntype: Custom\nstatus: open\npriority: 1\ncreated_at: date\nupdated_at: date\nbody: retained\n"
            ),
        )?;
    }
    // This refuses under the old whole-corpus lookup before reaching the target.
    std::fs::write(
        tracker.join("custom-types/nested/sample-0000.toon"),
        "<<<<<<< damaged\n",
    )?;
    let workspace = super::Workspace::discover(directory.path())?;
    ITEM_OPENS.set(0);
    assert_eq!(workspace.get("sample-2999")?.body, "retained");
    assert_eq!(ITEM_OPENS.get(), 1);
    ITEM_OPENS.set(0);
    assert!(matches!(
        workspace.get("missing"),
        Err(PmRustError::ItemNotFound { .. })
    ));
    assert_eq!(ITEM_OPENS.get(), 0);
    Ok(())
}

/// Duplicate IDs come from directory entries before any content can hide the collision.
#[test]
fn single_item_get_checks_listing_duplicates_and_strict_target()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let tracker = directory.path().join(".agents/pm");
    std::fs::create_dir_all(tracker.join("tasks"))?;
    std::fs::create_dir_all(tracker.join("custom"))?;
    std::fs::write(tracker.join("settings.json"), "{}")?;
    let path = tracker.join("tasks/sample-one.toon");
    let duplicate = tracker.join("custom/sample-one.toon");
    std::fs::write(&path, "malformed target")?;
    std::fs::write(&duplicate, "different malformed target")?;
    let workspace = super::Workspace::discover(directory.path())?;
    ITEM_OPENS.set(0);
    assert!(matches!(
        workspace.get("sample-one"),
        Err(PmRustError::DuplicateItemId { .. })
    ));
    assert_eq!(ITEM_OPENS.get(), 0);
    std::fs::remove_file(&duplicate)?;
    for content in [
        "<<<<<<< ours\n",
        "bad: incomplete",
        "id: different\ntitle: Example\ntype: Task\nstatus: open\npriority: 1\ncreated_at: date\nupdated_at: date\n",
    ] {
        std::fs::write(&path, content)?;
        assert!(matches!(
            workspace.get("sample-one"),
            Err(PmRustError::InvalidItemDocument { .. })
        ));
    }
    Ok(())
}

/// Directory-entry metadata failures retain the failing entry, rather than guessing its type.
#[test]
fn lookup_listing_type_failure_preserves_entry_path() {
    let path = Path::new("tasks/sample-one.toon");
    assert!(
        matches!(super::listing_type(path, Err(io::Error::other("fixture"))), Err(PmRustError::Io { path: failed, .. }) if failed == path)
    );
}

/// Streaming readers still reject duplicate decoded identities, independently of projection.
#[test]
fn streamed_items_refuse_duplicate_ids() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let tracker = directory.path().join(".agents/pm");
    std::fs::create_dir_all(tracker.join("tasks"))?;
    std::fs::write(tracker.join("settings.json"), "{}")?;
    let content = "id: same\ntitle: Example\ntype: Task\nstatus: open\npriority: 1\ncreated_at: date\nupdated_at: date\n";
    std::fs::create_dir_all(tracker.join("custom"))?;
    for folder in ["tasks", "custom"] {
        std::fs::write(tracker.join(format!("{folder}/same.toon")), content)?;
    }
    for index in 0..70 {
        let id = format!("tail-{index:03}");
        std::fs::write(
            tracker.join(format!("tasks/{id}.toon")),
            content.replace("id: same", &format!("id: {id}")),
        )?;
    }
    // Preserve source-order refusal precedence even when a later worker fails I/O.
    std::fs::write(tracker.join("tasks/zzz-invalid.toon"), [0xff])?;
    let workspace = super::Workspace::discover(directory.path())?;
    assert!(matches!(
        workspace.read_items(),
        Err(PmRustError::DuplicateItemId { .. })
    ));
    let items = workspace
        .stream_items(crate::read_projection::Projection::List)?
        .collect::<Result<Vec<_>, _>>();
    assert!(matches!(items, Err(PmRustError::DuplicateItemId { .. })));
    assert!(matches!(
        workspace.search("example", &crate::SearchOptions::default()),
        Err(PmRustError::DuplicateItemId { .. })
    ));
    Ok(())
}

/// Summary streaming preserves sorting, totals, cross-item filters and raw read failures.
#[test]
fn sdk_streamed_summary_selection_and_read_failures() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().join(".agents/pm");
    std::fs::create_dir_all(root.join("tasks"))?;
    std::fs::write(root.join("settings.json"), "{}")?;
    for id in ["sample-one", "sample-two"] {
        let status = if id == "sample-two" { "closed" } else { "open" };
        std::fs::write(
            root.join(format!("tasks/{id}.toon")),
            format!(
                "id: {id}\ntitle: Needle\ntype: Task\nstatus: {status}\npriority: 1\ntags[1]: alpha\ncreated_at: date\nupdated_at: date\n"
            ),
        )?;
    }
    let workspace = super::Workspace::discover(directory.path())?;
    let summary = workspace.list(crate::ItemFilter::default())?;
    assert_eq!(summary.total, 2);
    let complete = workspace.list_page(
        &crate::ItemFilter::default(),
        &crate::ListOptions {
            all: true,
            ..Default::default()
        },
        "2026-08-22T10:00:00.000Z",
    )?;
    assert_eq!(complete["count"], 2);
    let selected = workspace.list(crate::ItemFilter {
        status: Some("closed".to_owned()),
        ..Default::default()
    })?;
    assert_eq!(selected.items.len(), 1);
    assert_eq!(selected.items[0].id, "sample-two");
    assert_eq!(selected.total, 2);
    assert_eq!(
        summary
            .items
            .iter()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>(),
        ["sample-one", "sample-two"]
    );
    let filters = crate::ItemFilter {
        id: Some("sample-one".to_owned()),
        ..Default::default()
    };
    let page = workspace.list_page(
        &filters,
        &crate::ListOptions {
            tag: Some("alpha".to_owned()),
            ..Default::default()
        },
        "2026-08-22T10:00:00.000Z",
    )?;
    assert_eq!(page["count"], 1);
    std::fs::write(root.join("tasks/sample-one.toon"), [0xff])?;
    assert!(matches!(
        workspace.get("sample-one"),
        Err(PmRustError::Io { .. })
    ));
    assert!(matches!(
        workspace.read_items(),
        Err(PmRustError::Io { .. })
    ));
    assert!(matches!(
        workspace.list(crate::ItemFilter::default()),
        Err(PmRustError::Io { .. })
    ));
    assert!(matches!(
        workspace.search("needle", &crate::SearchOptions::default()),
        Err(PmRustError::Io { .. })
    ));
    Ok(())
}

/// A lost tracker is a real initializer refusal for every direct streaming boundary.
#[test]
fn streamed_initializers_refuse_a_deleted_tracker() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().join(".agents/pm");
    std::fs::create_dir_all(&root)?;
    std::fs::write(root.join("settings.json"), "{}")?;
    let workspace = super::Workspace::discover(directory.path())?;
    std::fs::remove_dir_all(root)?;
    assert!(workspace.read_items().is_err());
    assert!(workspace.item_sources().is_err());
    assert!(
        workspace
            .stream_items(crate::read_projection::Projection::Summary)
            .is_err()
    );
    assert!(workspace.list(crate::ItemFilter::default()).is_err());
    Ok(())
}

/// A nested enumeration failure reaches the SDK selectors after readable settings.
#[test]
fn streamed_queries_refuse_unlistable_nested_directory() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    #[cfg(windows)]
    use std::os::windows::fs::OpenOptionsExt;
    #[cfg(unix)]
    if rustix::process::geteuid().is_root() {
        return Ok(());
    }
    let directory = tempfile::tempdir()?;
    let root = directory.path().join(".agents/pm");
    let locked = root.join("tasks/nested/locked");
    std::fs::create_dir_all(&locked)?;
    let locked = std::fs::canonicalize(locked)?;
    std::fs::write(root.join("settings.json"), "{}")?;
    let workspace = super::Workspace::discover(directory.path())?;
    #[cfg(unix)]
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))?;
    #[cfg(windows)]
    let held = std::fs::OpenOptions::new()
        .access_mode(1)
        .share_mode(0)
        .custom_flags(0x0200_0000)
        .open(&locked)?;
    let results = [
        workspace.get("missing").map(|_| ()),
        workspace.read_items().map(|_| ()),
        workspace.list(crate::ItemFilter::default()).map(|_| ()),
        workspace
            .list_page(
                &crate::ItemFilter::default(),
                &crate::ListOptions::default(),
                "2026-08-22T10:00:00.000Z",
            )
            .map(|_| ()),
        workspace
            .context(
                &crate::ContextOptions {
                    no_extension_health: true,
                    ..Default::default()
                },
                "2026-08-22T10:00:00.000Z",
            )
            .map(|_| ()),
        workspace
            .search("needle", &crate::SearchOptions::default())
            .map(|_| ()),
    ];
    #[cfg(unix)]
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700))?;
    #[cfg(windows)]
    drop(held);
    for result in results {
        assert!(matches!(result, Err(PmRustError::Io { path, .. }) if path == locked));
    }
    Ok(())
}

/// Only admitted starts omit corrupt/ambiguous lineage; ordinary ownership stays strict.
#[test]
fn round5_parent_index_scopes_unverifiable_admission() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().join(".agents/pm");
    let tasks = root.join("tasks");
    std::fs::create_dir_all(&tasks)?;
    std::fs::write(root.join("settings.json"), "{}")?;
    let document = "id: sample-own\ntitle: Work\ntype: Task\nstatus: open\npriority: 1\ncreated_at: date\nupdated_at: date\nbody: original\n";
    std::fs::write(tasks.join("sample-own.toon"), document)?;
    let gate = document.replace("sample-own", "sample-gate");
    for name in ["gate-one", "gate-two", "gate-three"] {
        std::fs::write(tasks.join(format!("{name}.toon")), &gate)?;
    }
    std::fs::write(tasks.join("bad-toon.toon"), "invalid")?;
    std::fs::write(tasks.join("bad-utf8.toon"), [0xff])?;
    let workspace = super::Workspace::discover(directory.path())?;
    assert!(workspace.read_parent_index(false).is_err());
    let admitted = workspace.read_parent_index(true)?;
    assert_eq!(admitted.len(), 1);
    assert!(admitted.contains_key("sample-own"));
    assert!(!admitted.contains_key("sample-gate"));
    assert_eq!(std::fs::read(tasks.join("bad-utf8.toon"))?, [0xff]);
    Ok(())
}

/// Invalid UTF-8 remains fatal to ordinary ownership and permission failures to every mode.
#[cfg(unix)]
#[test]
fn round5_parent_index_io_modes() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt as _;
    struct Restore(std::path::PathBuf, std::fs::Permissions);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, self.1.clone());
        }
    }
    let directory = tempfile::tempdir()?;
    let root = directory.path().join(".agents/pm");
    std::fs::create_dir_all(root.join("tasks"))?;
    std::fs::write(root.join("settings.json"), "{}")?;
    let path = root.join("tasks/bad.toon");
    std::fs::write(&path, [0xff])?;
    let workspace = super::Workspace::discover(directory.path())?;
    assert!(
        matches!(workspace.read_parent_index(false),Err(PmRustError::Io{source,..}) if source.kind()==io::ErrorKind::InvalidData)
    );
    let permissions = std::fs::metadata(&path)?.permissions();
    let original_mode = permissions.mode();
    {
        let _restore = Restore(path.clone(), permissions);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000))?;
        match std::fs::read(&path) {
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                for admitted in [false, true] {
                    assert!(
                        matches!(workspace.read_parent_index(admitted),Err(PmRustError::Io{source,..}) if source.kind()==io::ErrorKind::PermissionDenied)
                    );
                }
            }
            Ok(bytes) => {
                // DAC capabilities can bypass mode bits; retain both encoding assertions.
                assert_eq!(bytes, [0xff]);
                assert!(
                    matches!(workspace.read_parent_index(false),Err(PmRustError::Io{source,..}) if source.kind()==io::ErrorKind::InvalidData)
                );
                assert!(workspace.read_parent_index(true)?.is_empty());
            }
            Err(error) => return Err(error.into()),
        }
    }
    assert_eq!(
        std::fs::metadata(&path)?.permissions().mode(),
        original_mode
    );
    assert_eq!(std::fs::read(&path)?, [0xff]);
    Ok(())
}

/// Every platform exercises both admission modes before unrelated document enumeration.
#[test]
fn round7_parent_index_encoding_modes() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().join(".agents/pm");
    std::fs::create_dir_all(root.join("tasks"))?;
    std::fs::write(root.join("settings.json"), "{}")?;
    let path = root.join("tasks/bad.toon");
    std::fs::write(&path, [0xff])?;
    let workspace = super::Workspace::discover(directory.path())?;
    assert!(
        matches!(workspace.read_parent_index(false),Err(PmRustError::Io{source,..})if source.kind()==io::ErrorKind::InvalidData)
    );
    assert!(workspace.read_parent_index(true)?.is_empty());
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)?;
        let denied = std::fs::read(&path)
            .err()
            .ok_or("exclusive handle must prevent a second read")?;
        assert_eq!(denied.raw_os_error(), Some(32)); // ERROR_SHARING_VIOLATION
        for admitted in [false, true] {
            assert!(
                matches!(workspace.read_parent_index(admitted),Err(PmRustError::Io{source,..})if source.raw_os_error()==denied.raw_os_error() && source.kind()==denied.kind())
            );
        }
        drop(held);
    }
    assert_eq!(std::fs::read(path)?, [0xff]);
    Ok(())
}

/// Settings of another tool stand for the tracker below them, also with a comment
/// between a key and its colon, as editors allow it.
#[test]
fn commented_foreign_settings_select_the_tracker_below() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let project = std::fs::canonicalize(directory.path())?;
    let root = project.join(".agents/pm");
    std::fs::create_dir_all(&root)?;
    std::fs::write(root.join("settings.json"), "{}")?;
    for (settings, foreign) in [
        (r#"{ "editor" /* comment */: true }"#, true),
        ("{ \"editor\" // comment\n : true }", true),
        (r#"{ "id_prefix" /* comment */: "own-" }"#, false),
        // Text with comments is read without a parser: escapes, damage and stray signs.
        (r#"{ /**/ "a \"quoted\" name\\": 1 }"#, true),
        ("{ /**/ \"broken\n: 1 }", false),
        ("{ /**/ \"open", false),
        ("{ /**/ : 1, \"list\": [1] }", true),
        (r#"{ /**/ é, "outer": {"id_prefix": "x"} }"#, true),
        // Every element of a text or a list counts as a key, a number has none.
        (r#""editor""#, true),
        (r#"["editor"]"#, true),
        ("5", false),
        (r#"{ /* "editor": true */ }"#, false),
    ] {
        std::fs::write(project.join("settings.json"), settings)?;
        assert_eq!(
            super::Workspace::select(&project)?.pm_root(),
            if foreign { &root } else { &project },
            "{settings}"
        );
    }
    std::fs::remove_file(project.join("settings.json"))?;
    assert!(!super::foreign_settings(&project), "nothing to read");
    // Without a tracker below, foreign settings make no tracker, unless the folder keeps
    // the data of one.
    let other = project.join("other");
    std::fs::create_dir_all(other.join("history"))?;
    std::fs::write(other.join("settings.json"), r#"{"editor":true}"#)?;
    assert!(super::Workspace::select(&other).is_err());
    std::fs::write(other.join("history/own-1.jsonl"), "")?;
    assert_eq!(super::Workspace::select(&other)?.pm_root(), other);
    // A folder named like a tracker holds none without settings.
    let bare = project.join("bare/.agents/pm");
    std::fs::create_dir_all(&bare)?;
    assert!(super::Workspace::select(&bare).is_err());
    Ok(())
}

/// An explicit path selects itself or the tracker directly below it, never one above.
#[test]
fn explicit_selection_stays_at_the_named_path() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let project = std::fs::canonicalize(directory.path())?;
    let root = project.join(".agents/pm");
    let nested = project.join("app");
    std::fs::create_dir_all(&root)?;
    std::fs::create_dir_all(&nested)?;
    std::fs::write(root.join("settings.json"), "{}")?;
    // Without a settings file of its own, the project selects the tracker below it;
    // with one (GH-1902: a settings.json that names no key is not another tool's,
    // so it does not stand for the tracker below), the project is the tracker itself.
    for unrelated in [false, true] {
        if unrelated {
            std::fs::write(project.join("settings.json"), "{}")?;
        }
        assert_eq!(
            super::Workspace::select(&project)?.pm_root(),
            if unrelated { &project } else { &root }
        );
        assert_eq!(super::Workspace::select(&root)?.pm_root(), root);
    }
    let file = root.join("settings.json");
    for (path, code, exit) in [
        (&nested, "tracker_not_initialized", 3),
        (&project.join("absent"), "tracker_root_missing", 3),
        (&file, "tracker_root_not_directory", 2),
    ] {
        assert!(matches!(
            super::Workspace::select(path),
            Err(PmRustError::CommandRefusal { context, exit_code, .. })
                if context["code"] == code && exit_code == exit
        ));
    }
    // A folder with its own settings file is the tracker itself and never selects the
    // tracker above it; its settings fall back to the defaults when read (GH-1902).
    let plain = tempfile::tempdir()?;
    for folder in [nested.as_path(), plain.path()] {
        std::fs::write(folder.join("settings.json"), "{}")?;
        assert_eq!(
            super::Workspace::select(folder)?.pm_root(),
            // A temporary folder of macOS lies behind a link.
            std::fs::canonicalize(folder)?
        );
    }
    assert_eq!(super::Workspace::discover(&nested)?.pm_root(), root);
    // A folder named `pm` needs `.agents` above it to be a tracker without a prefix.
    let named = nested.join("pm");
    std::fs::create_dir(&named)?;
    std::fs::write(named.join("settings.json"), "{}")?;
    assert_eq!(super::Workspace::discover(&named)?.pm_root(), root);
    assert!(matches!(
        super::Workspace::discover_for_query(&project.join("absent"), false),
        Err(PmRustError::Io { .. })
    ));
    #[cfg(unix)]
    {
        std::fs::create_dir(nested.join(".agents"))?;
        std::os::unix::fs::symlink(&root, nested.join(".agents/pm"))?;
        assert_eq!(super::Workspace::discover(&nested)?.pm_root(), root);
        std::fs::remove_dir_all(nested.join(".agents"))?;
    }
    // `init` with an explicit path creates the tracker in that folder itself.
    std::fs::write(nested.join("settings.json"), r#"{"id_prefix":"app-"}"#)?;
    std::fs::create_dir(nested.join("inner"))?;
    assert_eq!(super::Workspace::select(&nested)?.pm_root(), nested);
    assert_eq!(crate::collections::project_root(&nested), nested);
    assert_eq!(crate::collections::project_root(&root), project);
    assert!(super::Workspace::select(std::path::Path::new("")).is_err());
    // The named tracker comes first, also when another one lies below it.
    std::fs::write(project.join("settings.json"), r#"{"id_prefix":"outer-"}"#)?;
    assert_eq!(super::Workspace::select(&project)?.pm_root(), project);
    assert_eq!(super::Workspace::select(&root)?.pm_root(), root);
    assert_eq!(super::Workspace::discover(&project)?.pm_root(), root);
    let absent = project.join("absent");
    assert_eq!(super::Workspace::opened(&absent).pm_root(), absent);
    // Items come from custom folders, also hidden ones, but never from another tracker below,
    // such as the one of a Git worktree. Some filesystems keep another letter case.
    for folder in [
        ".custom",
        ".agents/pm/tasks",
        ".git",
        ".worktrees/feature/.agents/pm/tasks",
        ".worktrees/other/.AGENTS/pm/tasks",
    ] {
        std::fs::create_dir_all(project.join(folder))?;
        std::fs::write(project.join(folder).join("item.toon"), "")?;
    }
    let selected = super::Workspace::select(&project)?;
    let listed = [project.join(".custom/item.toon")];
    assert_eq!(selected.item_paths()?, listed);
    assert_eq!(selected.lookup_paths(None)?, listed);
    assert_eq!(
        super::Workspace::discover(&nested.join("inner"))?.pm_root(),
        nested
    );
    Ok(())
}
