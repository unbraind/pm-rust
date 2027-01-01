//! Complete close field, history and output parity over a real disposable tracker.
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};
#[path = "support/mutation_differential.rs"]
mod mutation_differential;
#[path = "support/published_cli.rs"]
mod published_cli;
use mutation_differential::{copy_directory, run_minimal, write_driver};
const CLOCK: &str = "2026-08-22T10:00:00.000Z";
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Executes the pinned CLI under the existing fixed-clock recipe.
fn oracle(driver: &Path, root: &Path, args: &[&str]) -> Result<Output, Box<dyn std::error::Error>> {
    let mut arguments = vec![driver.to_string_lossy().into_owned()];
    arguments.extend(args.iter().map(ToString::to_string));
    run_minimal(
        &PathBuf::from(std::env::var("PM_NODE_INTERPRETER").unwrap_or_else(|_| "node".to_owned())),
        &arguments,
        root,
    )
}

/// Compares canonical item/history/session artifacts without masking any differences.
fn compare_artifacts(expected: &Path, actual: &Path) -> TestResult {
    let entries =
        |root: &Path| -> Result<std::collections::BTreeSet<std::ffi::OsString>, std::io::Error> {
            fs::read_dir(root)?
                .map(|entry| entry.map(|entry| entry.file_name()))
                .filter(|name| {
                    !matches!(
                        name.as_ref().ok().and_then(|name| name.to_str()),
                        Some("cache" | "locks" | "runtime")
                    )
                })
                .collect()
        };
    assert_eq!(entries(expected)?, entries(actual)?);
    if expected.join("runtime/session.json").is_file() {
        assert_eq!(
            fs::read(expected.join("runtime/session.json"))?,
            fs::read(actual.join("runtime/session.json"))?
        );
    }
    for entry in fs::read_dir(expected)? {
        let entry = entry?;
        let path = actual.join(entry.file_name());
        if entry.path().is_dir() {
            if !matches!(
                entry.file_name().to_str(),
                Some("cache" | "locks" | "runtime")
            ) {
                compare_artifacts(&entry.path(), &path)?;
            }
        } else {
            assert_eq!(
                fs::read_to_string(entry.path())?,
                fs::read_to_string(path)?,
                "{}",
                entry.file_name().to_string_lossy()
            );
        }
    }
    Ok(())
}

/// Closes identical before-images at the same root so recovery paths compare exactly.
fn compare_close(setup: &[Vec<&str>], fields: &[&str]) -> TestResult {
    compare_close_bootstrap(setup, fields, false)
}

/// Applies a setup step that no command offers, and returns whether the step was one.
fn edited_by_hand(root: &Path, step: &[&str]) -> Result<bool, Box<dyn std::error::Error>> {
    match step[0] {
        "__stale_session" => fs::write(
            root.join("locks/session-state.lock"),
            r#"{"id":"session-state","pid":1,"owner":"fixture","created_at":"2000-01-01T00:00:00Z","ttl_seconds":1800,"token":"fixture"}"#,
        )?,
        "__close_status" => configure_close_status(root, step[1], step[2])?,
        "__mark" => {
            let path = root.join("issues/sample-close.toon");
            let item = fs::read_to_string(&path)?;
            fs::write(path, format!("{item}duplicate_of: sample-canonical\n"))?;
        }
        "__append" => {
            let path = root.join(step[1]);
            let text = fs::read_to_string(&path)?;
            fs::write(path, format!("{text}{}", step[2]))?;
        }
        "__governance" => {
            let path = root.join("settings.json");
            let mut settings: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
            settings["governance"]["preset"] = serde_json::json!("custom");
            settings["governance"][step[1]] = serde_json::json!(step[2]);
            fs::write(path, serde_json::to_vec_pretty(&settings)?)?;
        }
        "__plan_mode" => {
            let path = root.join("plans/sample-plan.toon");
            let item = fs::read_to_string(&path)?;
            fs::write(path, item.replace(step[1], step[2]))?;
        }
        "__field" => fs::write(
            root.join("schema/fields.json"),
            format!(r#"{{"fields":[{}]}}"#, step[1]),
        )?,
        _ => return Ok(false),
    }
    Ok(true)
}

/// Names the close status in the workflows file, or only in the settings without that file.
fn configure_close_status(root: &Path, place: &str, status: &str) -> TestResult {
    let sidecar = root.join("schema/workflows.json");
    let path = if place == "sidecar" {
        sidecar.clone()
    } else {
        fs::remove_file(&sidecar)?;
        root.join("settings.json")
    };
    let mut document: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
    match place {
        "settings beside a partial sidecar" => {
            fs::write(&sidecar, r#"{"workflow":{"open_status":"open"}}"#)?;
        }
        "settings beside a blank sidecar" => {
            fs::write(&sidecar, r#"{"workflow":{"close_status":" "}}"#)?;
        }
        _ => {}
    }
    let workflow = if place == "sidecar" {
        &mut document["workflow"]
    } else {
        &mut document["schema"]["workflow"]
    };
    workflow["close_status"] = serde_json::json!(status);
    fs::write(path, serde_json::to_vec_pretty(&document)?)?;
    Ok(())
}

/// Exercises bootstrap scope at the same tracker path in both real CLIs.
fn compare_close_bootstrap(setup: &[Vec<&str>], fields: &[&str], scoped: bool) -> TestResult {
    compare_close_as(&["--author", "alpha"], setup, fields, scoped)
}

/// Closes as the named author, or as the one the environment resolves when none is named.
fn compare_close_as(
    author: &[&str],
    setup: &[Vec<&str>],
    fields: &[&str],
    scoped: bool,
) -> TestResult {
    let command = [&["close", "sample-close"], author, fields].concat();
    compare_command(setup, &command, scoped)
}

/// Runs one command on identical trackers in both CLIs and compares the receipt, the stored
/// items and their histories byte by byte.
#[allow(
    clippy::too_many_lines,
    reason = "Keep setup, snapshot restore and exact output comparisons together"
)]
fn compare_command(setup: &[Vec<&str>], command: &[&str], scoped: bool) -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("Close differential") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = write_driver(scratch.path(), &published)?;
    let tracker = tempfile::tempdir()?;
    for args in [
        vec!["init", "sample-", "--defaults"],
        vec![
            "create",
            "--id",
            "sample-close",
            "--title",
            "Closure fixture",
            "--type",
            "Issue",
            "--author",
            "alpha",
        ],
    ]
    .iter()
    .chain(setup)
    {
        if edited_by_hand(&tracker.path().join(".agents/pm"), args)? {
            continue;
        }
        let output = oracle(&driver, tracker.path(), args)?;
        let expected = if args[0] == "test" && args.contains(&"--run") {
            5
        } else {
            0
        };
        assert_eq!(
            output.status.code(),
            Some(expected),
            "setup {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let snapshot = tempfile::tempdir()?;
    copy_directory(
        &tracker.path().join(".agents"),
        &snapshot.path().join(".agents"),
    )?;
    let scope = tracker
        .path()
        .join(".agents/pm")
        .to_string_lossy()
        .into_owned();
    let mut args = if scoped {
        vec!["--pm-path", scope.as_str()]
    } else {
        vec![]
    };
    args.extend(command);
    let expected = oracle(&driver, tracker.path(), &args)?;
    let artifacts = tempfile::tempdir()?;
    copy_directory(
        &tracker.path().join(".agents"),
        &artifacts.path().join(".agents"),
    )?;
    fs::remove_dir_all(tracker.path().join(".agents"))?;
    copy_directory(
        &snapshot.path().join(".agents"),
        &tracker.path().join(".agents"),
    )?;
    let mut process = Command::new(env!("CARGO_BIN_EXE_pm-rust"));
    mutation_differential::isolate_environment(&mut process);
    let mut native_args = args.clone();
    let delimiter = native_args
        .iter()
        .position(|arg| *arg == "--")
        .unwrap_or(native_args.len());
    // Reads have no clock of their own.
    if args.iter().all(|arg| *arg != "get") {
        native_args.splice(delimiter..delimiter, ["--timestamp", CLOCK]);
    }
    let actual = process
        .current_dir(tracker.path())
        .env_remove("PM_PATH")
        .env("DO_NOT_TRACK", "1")
        .args(&native_args)
        .output()?;
    assert_eq!(
        actual.status.code(),
        expected.status.code(),
        "{command:?}: {}",
        String::from_utf8_lossy(&actual.stderr)
    );
    compare_artifacts(
        &artifacts.path().join(".agents/pm"),
        &tracker.path().join(".agents/pm"),
    )?;
    assert_eq!(
        String::from_utf8_lossy(&actual.stdout),
        String::from_utf8_lossy(&expected.stdout),
        "{command:?} stdout"
    );
    assert_eq!(
        String::from_utf8_lossy(&actual.stderr),
        String::from_utf8_lossy(&expected.stderr),
        "{command:?} stderr"
    );
    Ok(())
}

/// Every published single-item close flag persists exact fields and canonical history.
#[test]
fn close_fields_aliases_and_formats_match_oracle() -> TestResult {
    for output in [vec!["--json"], vec![]] {
        for fields in [
            vec![
                "Done",
                "--resolution",
                "  Fixed  ",
                "--expected-result",
                "  Works  ",
                "--actual-result",
                "  Works  ",
                "--validate-close",
                "strict",
                "--completed-at",
                "2026-08-21T08:00:00+02:00",
                "--message",
                "Evidence",
            ],
            vec![
                "--close-reason",
                "Alias",
                "--resolution",
                "Fixed",
                "--expected",
                "Works",
                "--actual",
                "Works",
                "--validate-close",
            ],
            vec![
                "-r",
                "Short reason",
                "-m",
                "History",
                "--validate-close",
                "disabled",
                "--completed-at",
                "-1d",
            ],
            vec![
                "--resolution",
                "Reason fallback",
                "--expected",
                "",
                "--actual",
                "  ",
                "--validate-close",
                "off",
            ],
            vec!["-m", "Message fallback", "--completed-at", "now"],
            vec!["Done", "--completed-at", "2026-08-20"],
            vec![
                "",
                "--reason",
                "Canonical",
                "--close-reason",
                "Alias",
                "--expected-result",
                "Canonical",
                "--expected",
                "Alias",
                "--actual-result",
                "Canonical",
                "--actual",
                "Alias",
            ],
            vec![
                "--close-reason",
                "Alias",
                "--reason",
                "Canonical",
                "--expected",
                "Alias",
                "--expected-result",
                "Canonical",
                "--actual",
                "Alias",
                "--actual-result",
                "Canonical",
            ],
            vec![
                "--reason",
                " ",
                "--close-reason",
                "Alias",
                "--resolution",
                "First",
                "--resolution",
                "Last",
            ],
        ] {
            let mut flags = fields;
            flags.extend(&output);
            compare_close(&[], &flags)?;
        }
    }
    Ok(())
}

/// Missing evidence, invalid validation modes and completion input refuse identically.
#[test]
fn close_validation_errors_match_oracle() -> TestResult {
    for fields in [
        vec!["Done", "--validate-close", "strict", "--json"],
        vec![
            "Done",
            "--validate-close",
            "strict",
            "--resolution",
            "Fixed",
            "--expected",
            "Works",
            "--actual",
            " ",
            "--json",
        ],
        vec!["Done", "--validate-close", "invalid", "--json"],
        vec!["Done", "--completed-at", "invalid", "--json"],
        vec!["Done", "--completed-at", "2026-02-30", "--json"],
        vec!["Done", "--completed-at", "2026-13-01", "--json"],
        vec!["Done", "--completed-at", "+3d+1h", "--json"],
        vec!["Done", "--completed-at", "not-a-date", "--json"],
        vec!["Done", "--completed-at", "2026-xx-01", "--json"],
        vec!["Done", "--completed-at", "+1200000000m", "--json"],
        vec!["Done", "--completed-at", "+1q", "--json"],
        vec!["Done", "--validate-close", "warn", "--json"],
        vec!["Done", "--validate-close", "warn"],
    ] {
        compare_close(&[], &fields)?;
    }
    let absent = format!("sample-{}", "x".repeat(130));
    compare_close(&[], &["Done", "--duplicate-of", &absent, "--json"])?;
    Ok(())
}

/// Duplicate targets fill missing evidence and preserve explicit resolution overrides.
#[test]
fn close_duplicate_and_repeat_controls_match_oracle() -> TestResult {
    let canonical = vec![
        "create",
        "--id",
        "sample-canonical",
        "--title",
        "Canonical",
        "--type",
        "Task",
        "--author",
        "alpha",
    ];
    for fields in [
        vec![
            "--duplicate-of",
            "sample-canonical",
            "--validate-close",
            "strict",
            "--json",
        ],
        vec!["-d", "sample-canonical", "--resolution", "Custom", "--json"],
        vec!["--duplicate-of", "sample-close", "--json"],
        vec!["--duplicate-of", "sample-absent", "--json"],
    ] {
        compare_close(std::slice::from_ref(&canonical), &fields)?;
    }
    for fields in [vec!["Again", "--json"], vec!["Again", "--force", "--json"]] {
        compare_close(&[vec!["close", "sample-close", "First"]], &fields)?;
    }
    compare_close(
        &[vec!["claim", "sample-close", "--author", "alpha"]],
        &["Done", "--release-assignment", "--json"],
    )?;
    compare_close(
        &[
            vec!["claim", "sample-close", "--author", "alpha"],
            vec!["close", "sample-close", "First"],
        ],
        &["Again", "--force", "--release-assignment", "--json"],
    )?;
    Ok(())
}

/// A refused repeat close must keep supplied evidence as data in the guarded update.
#[test]
fn terminal_retry_preserves_evidence_in_both_wire_formats() -> TestResult {
    for (json, scoped) in [(true, false), (false, false), (false, true), (true, true)] {
        let mut fields = vec![
            "Again",
            "--resolution=-option",
            "--expected-result",
            "  verified outcome  ",
            "--actual-result=--force",
        ];
        if json {
            fields.push("--json");
        }
        compare_close_bootstrap(&[vec!["close", "sample-close", "First"]], &fields, scoped)?;
    }
    Ok(())
}

/// GH-1904: a canceled item closes under the ordinary reason rules, and the closure
/// stores its own reason and completion time in place of the ones the earlier closure
/// left behind. A second closure is the repeat closure, refused as `terminal_state_conflict`
/// in both wire formats.
#[test]
fn canceled_item_closes_again_with_its_own_reason_and_completion() -> TestResult {
    let reopen = vec![
        "update",
        "sample-close",
        "--status",
        "canceled",
        "--author",
        "alpha",
    ];
    let first = vec!["close", "sample-close", "First"];
    for fields in [
        vec!["--json"],
        vec!["Done", "--json"],
        vec!["Done"],
        vec![
            "Done",
            "--completed-at",
            "2026-08-21T10:00:00.123Z",
            "--json",
        ],
    ] {
        compare_close(&[first.clone(), reopen.clone()], &fields)?;
    }
    for fields in [vec!["Again", "--json"], vec!["Again"]] {
        compare_close(
            &[
                first.clone(),
                reopen.clone(),
                vec!["close", "sample-close", "Second"],
            ],
            &fields,
        )?;
    }
    Ok(())
}

/// A closure stores the close status of the project, named in the workflows file or only in
/// the settings, and an item in that status is closed already.
#[test]
fn configured_close_status_matches_oracle() -> TestResult {
    for (place, status) in [
        ("sidecar", "done"),
        ("sidecar", " "),
        ("settings", "done"),
        ("settings", " "),
        ("settings beside a partial sidecar", "done"),
        ("settings beside a blank sidecar", "done"),
    ] {
        let configured = [
            vec!["schema", "add-status", "done", "--role", "terminal"],
            vec!["__close_status", place, status],
        ];
        compare_close(&configured, &["Shipped", "--json"])?;
        let mut repeated = configured.to_vec();
        repeated.push(vec!["close", "sample-close", "First"]);
        compare_close(&repeated, &["Again", "--json"])?;
    }
    Ok(())
}

/// Without a required reason, the receipt names the reason that a closure drops.
#[test]
fn dropped_close_reason_counts_as_a_changed_field() -> TestResult {
    compare_close(
        &[
            vec![
                "config",
                "set",
                "governance-require-close-reason",
                "--policy",
                "disabled",
            ],
            vec![
                "update",
                "sample-close",
                "--status",
                "canceled",
                "--close-reason",
                "Not needed",
                "--author",
                "alpha",
            ],
        ],
        &["--json"],
    )
}

/// Stored evidence survives blank options; strict governance validates author-controlled reasons.
#[test]
fn close_existing_evidence_children_and_governance_match_oracle() -> TestResult {
    let evidence = vec![
        "update",
        "sample-close",
        "--resolution",
        "Stored",
        "--expected-result",
        "Expected",
        "--actual-result",
        "Actual",
        "--author",
        "alpha",
    ];
    compare_close(
        std::slice::from_ref(&evidence),
        &[
            "Done",
            "--resolution",
            " ",
            "--expected-result",
            "",
            "--actual-result",
            " ",
            "--validate-close",
            "strict",
            "--json",
        ],
    )?;
    for mode in ["off", "warn", "strict"] {
        compare_close(
            &[
                evidence.clone(),
                vec![
                    "create",
                    "--id",
                    "sample-child",
                    "--title",
                    "Child",
                    "--type",
                    "Task",
                    "--parent",
                    "sample-close",
                    "--author",
                    "alpha",
                ],
            ],
            &["Done", "--validate-close", mode, "--json"],
        )?;
    }
    compare_close(
        &[vec![
            "config",
            "set",
            "governance-require-close-reason",
            "--policy",
            "enabled",
        ]],
        &["--json"],
    )?;
    compare_close(&[], &["--json"])?;
    compare_close(
        &[vec![
            "close",
            "sample-close",
            "First",
            "--completed-at",
            "2026-08-19T00:00:00.000Z",
        ]],
        &["Again", "--force", "--json"],
    )?;
    for completion in ["+2h", "-1w", "+6m", "20260820", "2026-08-21T10:00:00.123Z"] {
        compare_close(&[], &["Done", "--completed-at", completion, "--json"])?;
    }
    Ok(())
}

/// Records one failing run of a linked test on the item.
fn failing_linked_test() -> [Vec<&'static str>; 3] {
    [
        vec![
            "config",
            "set",
            "test-result-tracking",
            "--policy",
            "enabled",
        ],
        vec![
            "test",
            "sample-close",
            "--add",
            "command=exit 7",
            "--author",
            "alpha",
        ],
        vec!["test", "sample-close", "--run", "--author", "alpha"],
    ]
}

/// Strict and warning closes use the latest recorded failure when run tracking is enabled.
#[test]
fn close_checks_recorded_linked_test_failures() -> TestResult {
    let setup = failing_linked_test();
    for mode in ["strict", "warn", "off"] {
        compare_close(
            &setup,
            &[
                "Done",
                "--resolution",
                "Fixed",
                "--expected-result",
                "Expected",
                "--actual-result",
                "Actual",
                "--validate-close",
                mode,
                "--json",
            ],
        )?;
    }
    // The work of a duplicate is done elsewhere, so its own failure does not count.
    let mut setup = setup.to_vec();
    setup.push(canonical_item("sample-canonical"));
    compare_close(
        &setup,
        &[
            "--duplicate-of",
            "sample-canonical",
            "--validate-close",
            "strict",
            "--json",
        ],
    )
}

/// A strict close over unfinished work prints the same advice in both wire formats, in and
/// out of an explicit scope, and names an author only when the caller did.
#[test]
fn unfinished_close_refusals_match_oracle_in_both_wire_formats() -> TestResult {
    let mut child = task_arguments("sample-child");
    child.extend(["--parent", "sample-close"]);
    let failing = failing_linked_test();
    let mut both = failing.to_vec();
    both.push(child.clone());
    let strict = [
        "Done",
        "--resolution=Fixed",
        "--expected-result=Expected",
        "--actual-result=Actual",
        "--validate-close",
        "strict",
        "--completed-at",
        "2026-08-20",
        "--message",
        "Evidence",
        "--force",
    ];
    for setup in [&[child][..], &failing[..], &both[..]] {
        compare_close_bootstrap(setup, &strict, true)?;
        compare_close_as(&[], setup, &strict, false)?;
    }
    let mut warn = strict;
    warn[5] = "warn";
    compare_close_as(&[], &failing, &warn, false)
}

/// Builds the item that a duplicate names.
fn canonical_item(id: &str) -> Vec<&str> {
    vec![
        "create",
        "--id",
        id,
        "--title",
        "Canonical",
        "--type",
        "Task",
        "--author",
        "alpha",
    ]
}

/// GH-1936: the mark of an earlier closure leaves with that closure, together with the
/// reason and the evidence pm wrote for it. Evidence of the caller stays.
#[test]
fn earlier_duplicate_mark_leaves_with_its_closure() -> TestResult {
    let canonical = canonical_item("sample-canonical");
    let duplicate = vec![
        "close",
        "sample-close",
        "--duplicate-of",
        "sample-canonical",
    ];
    let mut explained = duplicate.clone();
    explained.extend(["--reason", "Own reason", "--resolution", "Own resolution"]);
    let cancel = vec![
        "update",
        "sample-close",
        "--status",
        "canceled",
        "--author",
        "alpha",
    ];
    for (closure, canceled, fields) in [
        (&duplicate, true, vec!["Real reason", "--json"]),
        (&duplicate, false, vec!["Real reason", "--force", "--json"]),
        (
            &duplicate,
            true,
            vec!["Real reason", "--validate-close", "strict", "--json"],
        ),
        (
            &duplicate,
            true,
            vec!["--duplicate-of", "sample-canonical", "--json"],
        ),
        (
            &duplicate,
            true,
            vec!["--duplicate-of", "sample-second", "--json"],
        ),
        (&explained, true, vec!["Real reason", "--json"]),
    ] {
        let mut setup = vec![
            canonical.clone(),
            canonical_item("sample-second"),
            closure.clone(),
        ];
        if canceled {
            setup.push(cancel.clone());
        }
        compare_close(&setup, &fields)?;
    }
    Ok(())
}

/// A schema field that stores the mark keeps it on active work, and one that owns its name
/// or forbids unsetting it withdraws the command that removes the mark.
#[test]
fn schema_fields_decide_about_the_duplicate_mark() -> TestResult {
    let circular = vec![
        "close",
        "sample-canonical",
        "--duplicate-of",
        "sample-close",
        "--author",
        "alpha",
    ];
    let stores = r#"{"key":"twin_of","metadata_key":"duplicate_of","type":"string"}"#;
    let keeps = r#"{"key":"twin","cli_flag":"--duplicate-of","commands":["update"]}"#;
    for field in [None, Some(stores), Some(keeps)] {
        let mut marked = vec![canonical_item("sample-canonical"), vec!["__mark"]];
        marked.extend(field.map(|field| vec!["__field", field]));
        compare_close(&marked, &["Done", "--json"])?;
    }
    // The closure that set the mark ends also where a field stores it.
    compare_close(
        &[
            canonical_item("sample-canonical"),
            vec![
                "close",
                "sample-close",
                "--duplicate-of",
                "sample-canonical",
            ],
            vec!["__field", stores],
        ],
        &["Done", "--force", "--json"],
    )?;
    for (field, scoped) in [(None, true), (Some(stores), false), (Some(keeps), false)] {
        let mut target = vec![canonical_item("sample-canonical"), circular.clone()];
        target.extend(field.map(|field| vec!["__field", field]));
        compare_close_bootstrap(
            &target,
            &["--duplicate-of", "sample-canonical", "--force", "--json"],
            scoped,
        )?;
    }
    let mut chained = circular;
    chained[3] = "sample-second";
    compare_close(
        &[
            canonical_item("sample-canonical"),
            canonical_item("sample-second"),
            chained,
        ],
        &["--duplicate-of", "sample-canonical", "--json"],
    )
}

/// GH-1931: work in a done status keeps the time it was done when it is closed.
#[test]
fn done_status_keeps_its_completion_time() -> TestResult {
    let verified = [
        vec![
            "schema",
            "add-status",
            "verified",
            "--role",
            "terminal_done",
        ],
        vec![
            "update",
            "sample-close",
            "--status",
            "verified",
            "--author",
            "alpha",
        ],
        vec![
            "update",
            "sample-close",
            "--completed-at",
            "2026-08-19T00:00:00.000Z",
            "--author",
            "alpha",
        ],
    ];
    compare_close(&verified, &["Shipped", "--json"])?;
    compare_close(
        &verified,
        &["Shipped", "--completed-at", "2026-08-20", "--json"],
    )
}

/// Builds an ordinary task through the oracle's create command.
fn task_arguments(id: &str) -> Vec<&str> {
    vec![
        "create",
        "--id",
        id,
        "--title",
        "Related fixture",
        "--type",
        "Task",
        "--author",
        "alpha",
    ]
}

/// Multiple children, predecessor edges and foreign ownership retain exact receipts.
#[test]
fn close_container_predecessor_and_ownership_receipts_match_oracle() -> TestResult {
    let mut children = vec![
        task_arguments("sample-child-z"),
        task_arguments("sample-child-a"),
    ];
    for child in &mut children {
        child.extend(["--parent", "sample-close"]);
    }
    compare_close(&children, &["Done", "--validate-close", "warn", "--json"])?;
    compare_close(
        &[
            task_arguments("sample-prior"),
            task_arguments("sample-other"),
            vec![
                "update",
                "sample-close",
                "--blocked-by",
                "sample-prior",
                "--blocked-reason",
                "Waiting",
                "--dep",
                "id=sample-other,kind=blocked_by",
                "--author",
                "alpha",
            ],
        ],
        &["Done", "--json"],
    )?;
    for preset in ["default", "strict"] {
        for forced in [false, true] {
            let mut fields = vec!["Done", "--json"];
            if forced {
                fields.push("--force");
            }
            compare_close(
                &[
                    vec!["config", "set", "governance-preset", "--policy", preset],
                    vec!["claim", "sample-close", "--author", "beta"],
                ],
                &fields,
            )?;
        }
    }
    Ok(())
}

/// Assignment release preserves no-op counts and reports durable partial failures.
#[test]
fn close_assignment_release_boundaries_match_oracle() -> TestResult {
    compare_close(&[], &["Done", "--release-assignment", "--json"])?;
    compare_close(&[], &["Done", "--release-assignment"])?;
    compare_close(
        &[
            vec!["claim", "sample-close", "--author", "alpha"],
            vec!["__stale_session"],
        ],
        &["Done", "--release-assignment", "--json"],
    )?;
    Ok(())
}

/// Missing evidence is inserted before the delimiter while preserving the positional close reason.
#[test]
fn delimited_close_recovery_matches_published_bytes() -> TestResult {
    compare_close(&[], &["--validate-close", "strict", "--json", "--", "Done"])?;
    compare_close(&[], &["--validate-close", "strict", "--", "Done"])?;
    Ok(())
}

/// Composed close clears an existing claim and accounts for both ownership fields exactly.
#[test]
fn round5_claimed_close_release_matches_published_bytes() -> TestResult {
    compare_close(
        &[vec!["claim", "sample-close", "--author", "alpha", "--json"]],
        &[
            "Done",
            "--validate-close",
            "off",
            "--release-assignment",
            "--json",
        ],
    )
}

/// Option-shaped positional reasons survive unchanged in the published same-close retry.
#[test]
fn round10_delimited_option_reasons_match_oracle() -> TestResult {
    for reason in ["--timestamp=done", "--expected"] {
        for json in [false, true] {
            let mut fields = vec!["--validate-close", "strict"];
            if json {
                fields.push("--json");
            }
            fields.extend(["--", reason]);
            compare_close(&[], &fields)?;
        }
    }
    Ok(())
}

/// Delimited scope-shaped reasons preserve the real scope in exact published refusal bytes.
#[test]
fn round11_scoped_close_reason_matches_oracle() -> TestResult {
    compare_close_bootstrap(
        &[],
        &[
            "--validate-close",
            "strict",
            "--json",
            "--",
            "--pm-path=literal",
        ],
        true,
    )
}

/// The oracle withdraws a retry with blank evidence before a delimiter; retain exact policy.
#[test]
fn round14_blank_evidence_retry_matches_published_policy() -> TestResult {
    compare_close(
        &[],
        &[
            "--actual-result",
            " ",
            "--validate-close",
            "strict",
            "--json",
            "--",
            "Done",
        ],
    )
}

/// Invokes native pm with only the deterministic clock added to the supplied argv.
fn native_retry(root: &Path, args: &[&str]) -> Result<Output, std::io::Error> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pm-rust"));
    mutation_differential::isolate_environment(&mut command);
    command
        .current_dir(root)
        .args(args)
        .args(["--timestamp", CLOCK])
        .output()
}

/// Compare the two real processes and all persisted bytes starting from one snapshot.
fn compare_update(driver: &Path, root: &Path, args: &[&str], exit: i32) -> TestResult {
    let before = tempfile::tempdir()?;
    let tracker = root.join(".agents/pm");
    copy_directory(&tracker, before.path())?;
    let expected = oracle(driver, root, args)?;
    assert_eq!(
        expected.status.code(),
        Some(exit),
        "{}",
        String::from_utf8_lossy(&expected.stderr)
    );
    let after = tempfile::tempdir()?;
    copy_directory(&tracker, after.path())?;
    if exit != 0 {
        compare_artifacts(before.path(), after.path())?;
    }
    fs::remove_dir_all(&tracker)?;
    copy_directory(before.path(), &tracker)?;
    let actual = native_retry(root, args)?;
    assert_eq!(
        actual.status.code(),
        Some(exit),
        "{}",
        String::from_utf8_lossy(&actual.stderr)
    );
    assert_eq!(
        String::from_utf8(actual.stderr)?,
        String::from_utf8(expected.stderr)?
    );
    assert_eq!(
        String::from_utf8(actual.stdout)?,
        String::from_utf8(expected.stdout)?
    );
    compare_artifacts(after.path(), &tracker)
}

/// Replay the emitted argv against both the observed revision and a superseding edit.
#[test]
fn terminal_retry_update_matches_oracle_before_and_after_edit() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("Guarded update differential")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = write_driver(scratch.path(), &published)?;
    let tracker = tempfile::tempdir()?;
    let root = tracker.path();
    for args in [
        &["init", "sample-", "--defaults"][..],
        &[
            "create",
            "--id",
            "sample-close",
            "--title",
            "Fixture",
            "--type",
            "Issue",
            "--author",
            "alpha",
        ],
        &["close", "sample-close", "First", "--author", "alpha"],
    ] {
        assert!(oracle(&driver, root, args)?.status.success());
    }
    let scope = root.join(".agents/pm");
    let close = [
        "--pm-path",
        scope.to_str().ok_or("scope")?,
        "close",
        "sample-close",
        "Again",
        "--resolution=-literal",
        "--expected-result",
        "expected outcome",
        "--actual-result=--force",
        "--json",
    ];
    let refusal = native_retry(root, &close)?;
    assert_eq!(refusal.status.code(), Some(4));
    assert_eq!(refusal.stderr, oracle(&driver, root, &close)?.stderr);
    let payload: serde_json::Value = serde_json::from_slice(&refusal.stderr)?;
    let suggested: Vec<String> =
        serde_json::from_value(payload["recovery"]["suggested_retry_args"].clone())?;
    let mut retry: Vec<_> = suggested.iter().map(String::as_str).collect();
    let closed = tempfile::tempdir()?;
    copy_directory(&scope, closed.path())?;
    compare_update(&driver, root, &retry, 0)?;
    fs::remove_dir_all(&scope)?;
    copy_directory(closed.path(), &scope)?;
    let edit = [
        "update",
        "sample-close",
        "--title",
        "Intervening edit",
        "--author",
        "beta",
    ];
    assert!(oracle(&driver, root, &edit)?.status.success());
    compare_update(&driver, root, &retry, 4)?;
    retry.push("--json");
    compare_update(&driver, root, &retry, 4)?;
    let upper = "A".repeat(64);
    compare_update(
        &driver,
        root,
        &[
            "--expect-hash",
            &upper,
            "update",
            "sample-close",
            "--title",
            "Rejected",
            "--json",
        ],
        4,
    )?;
    let update = [
        "update",
        "sample-close",
        "--title",
        "Rejected",
        "--json",
        "--expect-hash",
    ];
    let mut conflicting = update.to_vec();
    let other = "b".repeat(64);
    conflicting.extend([upper.as_str(), "--expect-hash", &other]);
    compare_update(&driver, root, &conflicting, 2)?;
    for (guard, exit) in [
        ("bad".to_owned(), 2),
        (format!("sample-close={}", "A".repeat(64)), 4),
    ] {
        let mut args = update.to_vec();
        args.push(&guard);
        compare_update(&driver, root, &args, exit)?;
    }
    Ok(())
}

/// Multiple array edits count as a single changed field in the published update receipt.
#[test]
fn update_count_matches_oracle_for_replaced_tags() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("Update field count") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = write_driver(scratch.path(), &published)?;
    let tracker = tempfile::tempdir()?;
    let root = tracker.path();
    for args in [
        &["init", "sample-", "--defaults"][..],
        &[
            "create",
            "--id",
            "sample-close",
            "--title",
            "Fixture",
            "--type",
            "Issue",
            "--tags",
            "first,second",
            "--author",
            "alpha",
        ],
    ] {
        assert!(oracle(&driver, root, args)?.status.success());
    }
    for changes in [
        &["--tags", "third,fourth"][..],
        &[
            "--tags",
            "one,two,three",
            "--body",
            "Body",
            "--title",
            "Edited",
        ],
    ] {
        let mut args = vec!["update", "sample-close", "--author", "alpha", "--json"];
        args.extend_from_slice(changes);
        compare_update(&driver, root, &args, 0)?;
    }
    Ok(())
}

/// The advice to use a tracker beside the working folder quotes a path with a space.
#[test]
fn nearby_tracker_advice_quotes_its_path_like_the_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("Nearby tracker advice") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = write_driver(scratch.path(), &published)?;
    let folder = tempfile::tempdir()?;
    // Two trackers beside the working folder: the first by name is offered.
    for name in ["work tracker", "team tracker"] {
        let created = oracle(
            &driver,
            folder.path(),
            &["init", "near-", "--defaults", "--path", name],
        )?;
        assert!(created.status.success());
    }
    let args = ["--pm-path", "missing", "list", "--json"];
    let expected: serde_json::Value =
        serde_json::from_slice(&oracle(&driver, folder.path(), &args)?.stderr)?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_pm-rust"));
    mutation_differential::isolate_environment(&mut command);
    let output = command
        .current_dir(folder.path())
        .env_remove("PM_PATH")
        .args(args)
        .output()?;
    let actual: serde_json::Value = serde_json::from_slice(&output.stderr)?;
    assert_eq!(actual["examples"], expected["examples"]);
    assert!(actual["examples"][0].as_str().is_some_and(|example| {
        example.contains("team tracker\" <command>") || example.contains("team tracker' <command>")
    }));
    Ok(())
}

/// An update of the item as the author of the fixture.
fn update<'a>(fields: &[&'a str]) -> Vec<&'a str> {
    [&["update", "sample-close", "--author", "alpha"], fields].concat()
}

/// Results from before the closure, and a closure with results of its own.
fn closed_over_earlier_results() -> Vec<Vec<&'static str>> {
    vec![
        update(&["--expected-result", "Plan", "--actual-result", "Broken"]),
        vec![
            "close",
            "sample-close",
            "Done",
            "--expected-result",
            "Fixed",
            "--actual-result",
            "Works",
            "--author",
            "alpha",
        ],
    ]
}

/// An update that returns an ended item to active work removes the evidence of its end and
/// brings back what the item held before. A value of the same update wins.
#[test]
fn update_returns_ended_work_like_the_oracle() -> TestResult {
    let duplicate = vec![
        canonical_item("sample-canonical"),
        vec![
            "close",
            "sample-close",
            "--reason",
            "Same as one",
            "--duplicate-of",
            "sample-canonical",
            "--author",
            "alpha",
        ],
    ];
    let restored = closed_over_earlier_results();
    let mut canceled = vec![restored[0].clone()];
    canceled.push(update(&["--status", "canceled"]));
    let mut held = restored.clone();
    held.push(vec!["claim", "sample-close", "--force", "--author", "beta"]);
    held.push(vec!["__governance", "ownership_enforcement", "warn"]);
    let mut torn = restored.clone();
    torn.push(vec![
        "__append",
        "history/sample-close.jsonl",
        r#"{"ts":"2026"#,
    ]);
    let completed = vec![vec![
        "__append",
        "issues/sample-close.toon",
        "completed_at: \"2026-08-20T10:00:00.000Z\"\n",
    ]];
    for (setup, fields) in [
        (&duplicate, vec!["--status", "open", "--json"]),
        (&restored, vec!["--status", "open", "--json"]),
        (&restored, vec!["--status", "in_progress", "--json"]),
        (&restored, vec!["--status", "draft", "--json"]),
        (
            &restored,
            vec![
                "--status",
                "open",
                "--expected-result",
                "Mine",
                "--resolution",
                "Kept",
                "--json",
            ],
        ),
        (
            &restored,
            vec!["--status", "open", "--expected-result", "Fixed", "--json"],
        ),
        (
            &restored,
            vec![
                "--status",
                "open",
                "--expected-result",
                "",
                "--resolution",
                " ",
                "--json",
            ],
        ),
        (
            &restored,
            vec![
                "--status",
                "open",
                "--title",
                "Again",
                "--priority",
                "1",
                "--message",
                "Not done",
                "--json",
            ],
        ),
        // The value the item held before the closure counts as restored also when it is given.
        (
            &restored,
            vec!["--status", "open", "--expected-result", "Plan", "--json"],
        ),
        (&canceled, vec!["--status", "open", "--json"]),
        (&held, vec!["--status", "open", "--json"]),
        (&torn, vec!["--status", "open", "--json"]),
        (&completed, vec!["--status", "in_progress", "--json"]),
    ] {
        compare_command(setup, &update(&fields), false)?;
    }
    Ok(())
}

/// A plan that had ended gets back the mode in which it can be changed.
#[test]
fn update_returns_a_plan_to_its_earlier_mode() -> TestResult {
    let plan = [
        vec![
            "create",
            "--id",
            "sample-plan",
            "--title",
            "Plan",
            "--type",
            "Plan",
            "--author",
            "alpha",
        ],
        vec!["plan", "approve", "sample-plan", "--author", "alpha"],
        vec!["close", "sample-plan", "Done", "--author", "alpha"],
        vec!["__plan_mode", "plan_mode: approved", "plan_mode: completed"],
    ];
    compare_command(
        &plan,
        &[
            "update",
            "sample-plan",
            "--status",
            "open",
            "--author",
            "alpha",
            "--json",
        ],
        false,
    )
}

/// Between two end statuses the evidence stays. The completion time follows whether the work
/// is done, and canceling releases the claim.
#[test]
fn update_between_end_statuses_matches_the_oracle() -> TestResult {
    let verified = vec![
        "schema",
        "add-status",
        "verified",
        "--role",
        "terminal_done",
    ];
    let mut closed = closed_over_earlier_results();
    closed.insert(0, verified.clone());
    let mut foreign = closed.clone();
    foreign.push(vec!["claim", "sample-close", "--force", "--author", "beta"]);
    foreign.push(vec!["__governance", "ownership_enforcement", "none"]);
    let mut reverted = closed.clone();
    reverted.push(update(&["--status", "verified"]));
    let canceled = vec![
        update(&["--status", "canceled"]),
        vec!["claim", "sample-close", "--force", "--author", "alpha"],
    ];
    for (setup, fields) in [
        (&closed, vec!["--status", "canceled", "--json"]),
        (&closed, vec!["--status", "verified", "--json"]),
        (&reverted, vec!["--status", "open", "--json"]),
        (&vec![verified], vec!["--status", "verified", "--json"]),
        (&foreign, vec!["--status", "canceled", "--json"]),
        (&canceled, vec!["--title", "Still canceled", "--json"]),
    ] {
        compare_command(setup, &update(&fields), false)?;
    }
    Ok(())
}

/// An update to the close status is a closure: it needs a reason, obeys the close policy and
/// stores its other fields in the same write. Naming the status again closes nothing.
#[test]
fn update_to_the_close_status_is_a_closure() -> TestResult {
    let closed = vec![vec!["close", "sample-close", "Done", "--author", "alpha"]];
    let claimed = vec![vec!["claim", "sample-close", "--author", "beta"]];
    let child = vec![vec![
        "create",
        "--id",
        "sample-child",
        "--title",
        "Child",
        "--type",
        "Task",
        "--parent",
        "sample-close",
        "--author",
        "alpha",
    ]];
    let failing = failing_linked_test().to_vec();
    let marked = vec![
        canonical_item("sample-canonical"),
        vec![
            "close",
            "sample-close",
            "--duplicate-of",
            "sample-canonical",
            "--author",
            "alpha",
        ],
        update(&["--status", "canceled"]),
    ];
    let with_policy = |setup: &[Vec<&'static str>], policy: &'static str| {
        let mut setup = setup.to_vec();
        setup.push(vec!["__governance", "close_validation_default", policy]);
        setup
    };
    let evidence = [
        "--resolution",
        "R",
        "--expected-result",
        "E",
        "--actual-result",
        "A",
    ];
    let close = ["--status", "closed", "--message", "Closed by update"];
    let evidenced = [&close[..], &evidence, &["--json"]].concat();
    let readable = [&close[..], &evidence].concat();
    let plain = [&close[..], &["--json"]].concat();
    for (setup, fields) in [
        (vec![], plain.clone()),
        (
            vec![],
            [
                &evidenced[..],
                &[
                    "--title",
                    "New",
                    "--priority",
                    "0",
                    "--tags",
                    "b,a",
                    "--body",
                    "Text",
                    "--description",
                    "More",
                ],
            ]
            .concat(),
        ),
        (vec![], vec!["--status", "closed", "--json"]),
        (
            vec![],
            vec!["--status", "closed", "--resolution", "R", "--json"],
        ),
        (vec![update(&["--status", "canceled"])], plain.clone()),
        (marked, evidenced.clone()),
        (claimed, plain.clone()),
        (with_policy(&child, "warn"), plain.clone()),
        (with_policy(&child, "strict"), evidenced.clone()),
        (with_policy(&failing, "warn"), evidenced.clone()),
        (with_policy(&failing, "strict"), evidenced.clone()),
        (with_policy(&failing, "strict"), readable),
        (with_policy(&[], "strict"), plain.clone()),
        (
            with_policy(&[], "strict"),
            [&close[..], &["--resolution", "R"]].concat(),
        ),
        (with_policy(&[], "strict"), evidenced),
        (closed.clone(), vec!["--status", "closed", "--json"]),
        (closed.clone(), plain.clone()),
        (closed, [&plain[..], &["--title", "New"]].concat()),
    ] {
        compare_command(&setup, &update(&fields), false)?;
    }
    Ok(())
}

/// An id that names no item is refused alike by every command, with the ids close to it.
#[test]
fn unknown_items_are_refused_like_the_oracle() -> TestResult {
    for command in [
        &["update", "sample-clos", "--title", "New"][..],
        &["close", "sample-clos", "Done"],
        &["claim", "sample-clos"],
        &["release", "sample-clos"],
        &["comment", "sample-clos", "Text"],
    ] {
        let command = [command, &["--author", "alpha"]].concat();
        compare_command(&[], &command, false)?;
        // Native `comment` and `get` have one output format.
        if command[0] != "comment" {
            compare_command(&[], &[&command[..], &["--json"]].concat(), false)?;
        }
    }
    for id in ["sample-clos", "sample-entirely-other"] {
        compare_command(&[], &["get", id], false)?;
    }
    for command in ["start-task", "pause-task"] {
        let command = [command, "sample-clos", "--author", "alpha", "--json"];
        compare_command(&[], &command, false)?;
    }
    Ok(())
}

/// Every spelling of a status is stored as its id, and a name that no status has is refused.
#[test]
fn update_stores_the_id_of_a_status_like_the_oracle() -> TestResult {
    let mut queued = closed_over_earlier_results();
    queued.push(vec![
        "schema",
        "add-status",
        "queued",
        "--role",
        "active",
        "--alias",
        "todo",
    ]);
    for (setup, fields) in [
        (&vec![], vec!["--status", "In-Progress", "--json"]),
        (&vec![], vec!["--status", "cancelled", "--json"]),
        (
            &vec![],
            vec!["--status", "CLOSED", "--message", "Done", "--json"],
        ),
        (&queued, vec!["--status", "ToDo", "--json"]),
        (&queued, vec!["--status", "nonsense", "--json"]),
        (&queued, vec!["--status=nonsense", "--json"]),
        (&queued, vec!["--status", "nonsense", "--priority", "1"]),
        (&vec![], vec!["--status", "", "--title", "New", "--json"]),
    ] {
        compare_command(setup, &update(&fields), false)?;
    }
    Ok(())
}
