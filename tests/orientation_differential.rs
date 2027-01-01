//! Real CLI differential coverage for the native agent orientation commands.
use serde_json::{Value, json};
use sha2::Digest;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};
#[allow(dead_code)]
#[path = "support/mutation_differential.rs"]
mod mutation_differential;
#[path = "support/node_harness.rs"]
mod node_harness;
#[path = "support/parity_exit.rs"]
mod parity_exit;
#[path = "support/published_cli.rs"]
mod published_cli;
use mutation_differential::write_driver;
type TestResult = Result<(), Box<dyn std::error::Error>>;
const CLOCK: &str = "2026-08-22T10:00:00.000Z";

/// Invalid history filenames match the oracle before any escaped path can affect the refusal.
#[test]
fn history_invalid_filename_matches_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("history filename boundary") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    fixture(root.path(), &[])?;
    let outside = root.path().join(".agents/outside-x.jsonl");
    for present in [false, true] {
        if present {
            fs::write(&outside, "outside bytes must never be read\n")?;
        }
        for id in ["../../outside-x", "with:colon", "back\\slash"] {
            for json in [false, true] {
                let mut args = vec!["history", id];
                if json {
                    args.push("--json");
                }
                let expected = oracle(&driver, root.path(), &args)?;
                assert_eq!(expected.status.code(), Some(2));
                compare(&expected, &native(root.path(), &args)?, &args);
            }
        }
    }
    assert_eq!(fs::read(&outside)?, b"outside bytes must never be read\n");
    assert!(
        fs::read_dir(root.path().join(".agents/pm/locks"))?
            .next()
            .is_none()
    );
    Ok(())
}

/// The oracle preserves dangling display spellings in graphs but normalizes summary identities.
#[test]
fn deps_mixed_case_dangling_matches_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("mixed-case dependency identities")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    let mut start = item("sample-root", "Task", "open", 1);
    start["dependencies"] = json!([
        {"id":"sample-left","kind":"related","created_at":CLOCK},
        {"id":"sample-right","kind":"related","created_at":CLOCK},
        {"id":"SAMPLE-LEFT","kind":"related","created_at":CLOCK}
    ]);
    let mut left = item("sample-left", "Task", "open", 2);
    left["dependencies"] = json!([{"id":"sample-Missing","kind":"related","created_at":CLOCK}]);
    let mut right = item("sample-right", "Task", "open", 3);
    right["dependencies"] = json!([{"id":"SAMPLE-MISSING","kind":"related","created_at":CLOCK}]);
    fixture(root.path(), &[start, left, right])?;
    let before: Vec<_> = ["sample-root", "sample-left", "sample-right"]
        .iter()
        .map(|id| fs::read(root.path().join(format!(".agents/pm/tasks/{id}.toon"))))
        .collect::<Result<_, _>>()?;
    for format in ["tree", "graph"] {
        for summary in [false, true] {
            for encoding in [vec![], vec!["--json"]] {
                for bounds in [
                    vec![],
                    vec!["--max-depth", "1"],
                    vec!["--node-limit", "4"],
                    vec!["--edge-limit", "2"],
                ] {
                    let mut args = vec!["deps", "sample-root", "--format", format];
                    args.push(if summary { "--summary" } else { "--full" });
                    args.extend(&encoding);
                    args.extend(&bounds);
                    let expected = oracle(&driver, root.path(), &args)?;
                    assert!(expected.status.success());
                    compare(&expected, &native(root.path(), &args)?, &args);
                    if !encoding.is_empty() && bounds.is_empty() {
                        let output: Value = serde_json::from_slice(&expected.stdout)?;
                        assert_eq!(output["missing_count"], if summary { 1 } else { 2 });
                        assert_eq!(output["node_count"], if summary { 4 } else { 5 });
                        if !summary && format == "graph" {
                            assert_eq!(
                                output["graph"]["missing_ids"].as_array().map(Vec::len),
                                Some(2)
                            );
                            assert_eq!(output["graph"]["edges"].as_array().map(Vec::len), Some(4));
                        }
                    }
                }
            }
        }
    }
    for (id, bytes) in ["sample-root", "sample-left", "sample-right"]
        .iter()
        .zip(before)
    {
        assert_eq!(
            fs::read(root.path().join(format!(".agents/pm/tasks/{id}.toon")))?,
            bytes
        );
        assert_eq!(
            fs::read(root.path().join(format!(".agents/pm/history/{id}.jsonl")))?,
            b""
        );
    }
    Ok(())
}

/// Dependency reads retain the pinned oracle's dangling no-active-blocker scalar receipt.
#[test]
fn deps_no_active_blocker_matches_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("dependency sentinel receipt")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    let mut row = item("sample-sentinel", "Task", "open", 1);
    row["blocked_by"] = json!("no-active-blocker");
    fixture(root.path(), &[row])?;
    let before = fs::read(root.path().join(".agents/pm/tasks/sample-sentinel.toon"))?;
    for projection in [vec![], vec!["--format", "graph"], vec!["--summary"]] {
        for encoding in [vec![], vec!["--json"]] {
            for bounds in [vec![], vec!["--max-depth", "0"]] {
                let mut args = vec!["deps", "sample-sentinel"];
                args.extend(&projection);
                args.extend(&encoding);
                args.extend(&bounds);
                let expected = oracle(&driver, root.path(), &args)?;
                assert!(expected.status.success());
                compare(&expected, &native(root.path(), &args)?, &args);
            }
        }
    }
    assert_eq!(
        fs::read(root.path().join(".agents/pm/tasks/sample-sentinel.toon"))?,
        before
    );
    assert_eq!(
        fs::read(root.path().join(".agents/pm/history/sample-sentinel.jsonl"))?,
        b""
    );
    Ok(())
}

/// Non-Unicode host environment names and values cannot crash a context read.
#[cfg(unix)]
#[test]
fn context_non_unicode_environment_matches_oracle() -> TestResult {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    let Some(published) = published_cli::published_cli_or_skip("non-Unicode context") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    fixture(root.path(), &[item("sample-a", "Task", "open", 1)])?;
    for args in [
        vec!["context", "--limit", "1"],
        vec!["context", "--limit", "1", "--json"],
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pm-rust"));
        mutation_differential::isolate_environment(&mut command);
        let actual = command
            .current_dir(root.path())
            .env("HOME", root.path().join("synthetic-home"))
            .env("USERPROFILE", root.path().join("synthetic-home"))
            .env(OsString::from_vec(b"ORIENTATION_\xff".to_vec()), "fixture")
            .env("ORIENTATION_VALUE", OsString::from_vec(vec![0xfe]))
            .args(&args)
            .args(["--timestamp", CLOCK])
            .output()?;
        compare(&oracle(&driver, root.path(), &args)?, &actual, &args);
    }
    Ok(())
}

/// A configured progress status without the active role is excluded from active summaries.
#[test]
fn context_non_active_progress_matches_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("non-active progress context")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    let pm = root.path().join(".agents/pm");
    let statuses = json!([
        {"id":"open","roles":["active","default_open"]},
        {"id":"reviewing","roles":["blocked"]},
        {"id":"waiting","roles":["blocked"]},
        {"id":"closed","roles":["terminal","terminal_done","default_close"]}
    ]);
    let workflow = json!({"open_status":"open","in_progress_status":"reviewing"});
    let mut settings: Value = serde_json::from_slice(&fs::read(pm.join("settings.json"))?)?;
    settings["schema"]["statuses"] = statuses.clone();
    settings["schema"]["workflow"] = workflow.clone();
    fs::write(pm.join("settings.json"), serde_json::to_vec(&settings)?)?;
    fs::write(
        pm.join("schema/statuses.json"),
        json!({"statuses":statuses}).to_string(),
    )?;
    fs::write(
        pm.join("schema/workflows.json"),
        json!({"workflow":workflow}).to_string(),
    )?;
    for active_count in [0, 1, 3] {
        let mut rows = vec![
            item("sample-progress-a", "Task", "reviewing", 1),
            item("sample-progress-b", "Task", "reviewing", 2),
            item("sample-waiting", "Task", "waiting", 3),
        ];
        rows.extend(
            (0..active_count).map(|i| item(&format!("sample-active-{i}"), "Task", "open", 3)),
        );
        fixture(root.path(), &rows)?;
        // Refresh the oracle's derived snapshot after changing the fixture corpus.
        assert!(oracle(&driver, root.path(), &["context"])?.status.success());
        for args in [
            vec!["context", "--json"],
            vec!["context"],
            vec!["context", "--token-budget", "800", "--json"],
            vec!["context", "--token-budget", "400"],
        ] {
            let expected = oracle(&driver, root.path(), &args)?;
            assert!(
                args.contains(&"--token-budget") || expected.status.success(),
                "{}",
                String::from_utf8_lossy(&expected.stderr)
            );
            if args.contains(&"--json") && !args.contains(&"--token-budget") {
                let result: Value = serde_json::from_slice(&expected.stdout)?;
                assert_eq!(result["summary"]["open"], active_count);
                assert_eq!(result["summary"]["in_progress"], 2);
                assert_eq!(result["summary"]["in_progress_unowned"], 2);
            }
            compare(&expected, &native(root.path(), &args)?, &args);
        }
    }
    Ok(())
}

/// The progress advisory uses the published fallback and ECMAScript blank assignees.
#[test]
fn context_progress_and_blank_assignees_match_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("context progress fallback") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    let pm = root.path().join(".agents/pm");
    let path = pm.join("settings.json");
    let mut settings: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let rows: Vec<_> = [
        ("sample-bom", "\u{feff}"),
        ("sample-empty", ""),
        ("sample-owned", "alpha"),
        ("sample-next-line", "\u{85}"),
    ]
    .into_iter()
    .map(|(id, assignee)| {
        let mut row = item(id, "Task", "in_progress", 1);
        row["assignee"] = json!(assignee);
        row
    })
    .collect();
    fixture(root.path(), &rows)?;
    for (progress, expected_count) in [("  ", Some(2)), ("in_progress", Some(2)), ("unknown", None)]
    {
        let workflow = json!({"open_status":"open", "in_progress_status":progress});
        settings["schema"]["workflow"] = workflow.clone();
        fs::write(&path, settings.to_string())?;
        fs::write(
            pm.join("schema/workflows.json"),
            json!({"workflow":workflow}).to_string(),
        )?;
        let args = ["context", "--json"];
        let expected = oracle(&driver, root.path(), &args)?;
        let actual = native(root.path(), &args)?;
        for result in [expected, actual] {
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            let result: Value = serde_json::from_slice(&result.stdout)?;
            // `as_u64() == None` would also accept an explicit null or a string;
            // the advisory output omits the key entirely when nothing is in progress.
            if expected_count.is_some() {
                assert_eq!(
                    result["summary"]["in_progress_unowned"].as_u64(),
                    expected_count,
                    "{progress:?}"
                );
            } else {
                assert!(
                    result["summary"].get("in_progress_unowned").is_none(),
                    "{progress:?}: {}",
                    result["summary"]
                );
            }
        }
    }
    Ok(())
}

/// Unset workflow fields select the default open role, unless `in_progress` is defined.
#[test]
fn context_blank_workflow_resolves_default_open_before_progress() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("default open context progress")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    for (include_progress, omitted) in [(false, false), (true, false), (false, true), (true, true)]
    {
        let root = tempfile::tempdir()?;
        assert!(
            oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
                .status
                .success()
        );
        let pm = root.path().join(".agents/pm");
        let path = pm.join("settings.json");
        let mut settings: Value = serde_json::from_slice(&fs::read(&path)?)?;
        let mut statuses = vec![
            json!({"id":"alpha","order":1,"roles":["active"]}),
            json!({"id":"queued","order":2,"roles":["active","default_open"]}),
        ];
        let mut rows = vec![item("sample-alpha", "Task", "alpha", 1)];
        rows[0]["assignee"] = json!("another-agent");
        rows.push(item("sample-queued", "Task", "queued", 2));
        if include_progress {
            statuses.push(json!({"id":"in_progress","order":3,"roles":["active"]}));
            rows.push(item("sample-working", "Task", "in_progress", 3));
            rows.push(item("sample-working-two", "Task", "in_progress", 3));
        }
        let workflow = json!({"open_status":" ","in_progress_status":" "});
        settings["schema"]["statuses"] = json!(statuses);
        if omitted {
            settings["schema"]
                .as_object_mut()
                .ok_or("schema settings")?
                .remove("workflow");
            fs::remove_file(pm.join("schema/workflows.json"))?;
        } else {
            settings["schema"]["workflow"] = workflow.clone();
            fs::write(
                pm.join("schema/workflows.json"),
                json!({"workflow":workflow}).to_string(),
            )?;
        }
        fs::write(path, settings.to_string())?;
        // Embedded settings validate role names before the optional file is loaded.
        if !include_progress && omitted {
            statuses[1]["roles"][1] = json!(" default_open ");
        }
        fs::write(
            pm.join("schema/statuses.json"),
            json!({"statuses":statuses}).to_string(),
        )?;
        fixture(root.path(), &rows)?;
        let args = ["context", "--json"];
        let expected = oracle(&driver, root.path(), &args)?;
        assert!(
            expected.status.success(),
            "{}",
            String::from_utf8_lossy(&expected.stderr)
        );
        let result: Value = serde_json::from_slice(&expected.stdout)?;
        // A blank workflow resolves progress to the first active status (alpha) before
        // the default open (queued). Since 2026.12.26 the published summary counts only
        // unheld in-progress items as unowned, so the assigned alpha item is not.
        assert_eq!(
            result["summary"]["in_progress"],
            if include_progress { json!(2) } else { json!(1) }
        );
        assert_eq!(
            result["summary"]["open"],
            if include_progress { json!(2) } else { json!(1) }
        );
        assert_eq!(
            result["summary"]["in_progress_unowned"],
            if include_progress {
                json!(2)
            } else {
                Value::Null
            }
        );
        let actual = native(root.path(), &args)?;
        assert!(
            actual.status.success(),
            "{}",
            String::from_utf8_lossy(&actual.stderr)
        );
        let actual: Value = serde_json::from_slice(&actual.stdout)?;
        for field in [
            "open",
            "in_progress",
            "in_progress_unowned",
            "in_progress_idle",
        ] {
            assert_eq!(
                actual["summary"][field], result["summary"][field],
                "{field}"
            );
        }
    }
    Ok(())
}

/// If the preferred statuses are absent, activity uses the registry's first active role.
#[test]
fn context_blank_progress_falls_back_to_ordered_active_role() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("ordered context progress fallback")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    let pm = root.path().join(".agents/pm");
    let settings_path = pm.join("settings.json");
    let mut settings: Value = serde_json::from_slice(&fs::read(&settings_path)?)?;
    let statuses = json!([
        {"id":"zeta","order":10,"roles":["active"]},
        {"id":"alpha","order":10,"roles":["active"]},
        {"id":"closed","order":1,"roles":["terminal"]},
        {"id":"later","order":20,"roles":["active"]}
    ]);
    let workflow = json!({"open_status":"absent","in_progress_status":" "});
    settings["schema"]["statuses"] = statuses.clone();
    settings["schema"]["workflow"] = workflow.clone();
    fs::write(&settings_path, settings.to_string())?;
    fs::write(
        pm.join("schema/statuses.json"),
        json!({"statuses":statuses}).to_string(),
    )?;
    fs::write(
        pm.join("schema/workflows.json"),
        json!({"workflow":workflow}).to_string(),
    )?;
    fixture(
        root.path(),
        &[
            item("sample-first", "Task", "alpha", 1),
            item("sample-other", "Task", "zeta", 2),
            item("sample-later", "Task", "later", 3),
        ],
    )?;
    let args = ["context", "--json"];
    let expected = oracle(&driver, root.path(), &args)?;
    assert!(
        expected.status.success(),
        "{}",
        String::from_utf8_lossy(&expected.stderr)
    );
    let result: Value = serde_json::from_slice(&expected.stdout)?;
    assert_eq!(result["summary"]["in_progress_unowned"], 1);
    assert_eq!(result["summary"]["in_progress"], 1);
    compare(&expected, &native(root.path(), &args)?, &args);
    Ok(())
}

/// Context ranks by the latest substantive instant even when offsets reverse text order.
#[test]
fn context_focus_recency_uses_latest_instant() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("mixed offset focus recency") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    fixture(
        root.path(),
        &[
            item("sample-one", "Task", "open", 2),
            item("sample-two", "Task", "open", 2),
            item("sample-z", "Task", "open", 2),
        ],
    )?;
    for (id, timestamps) in [
        (
            "sample-one",
            &["2026-08-21T12:00:00Z", "2026-08-21T14:00:00+05:00"][..],
        ),
        ("sample-two", &["2026-08-21T11:00:00Z"][..]),
        ("sample-z", &["2026-08-21T10:00:00Z"][..]),
    ] {
        let events: Vec<_> = timestamps
            .iter()
            .map(|ts| {
                json!({
                    "op":"update", "ts":ts, "event_class":"substantive",
                    "patch":[{"op":"replace", "path":"/metadata/title", "value":"Updated title"}]
                })
            })
            .collect();
        fs::write(
            root.path().join(format!(".agents/pm/history/{id}.jsonl")),
            json_lines(&events),
        )?;
    }
    let args = ["context", "--json"];
    let expected = oracle(&driver, root.path(), &args)?;
    assert!(
        expected.status.success(),
        "{}",
        String::from_utf8_lossy(&expected.stderr)
    );
    let value: Value = serde_json::from_slice(&expected.stdout)?;
    assert_eq!(value["low_level"][0]["id"], "sample-one");
    assert_eq!(value["low_level"][1]["id"], "sample-two");
    compare(&expected, &native(root.path(), &args)?, &args);

    // Selecting the later spelling would leave only the 09:00 UTC event.
    let history = root.path().join(".agents/pm/history/sample-one.jsonl");
    let events = fs::read_to_string(&history)?;
    fs::write(&history, events.lines().last().ok_or("offset event")?)?;
    let output = native(root.path(), &args)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let with_earlier_instant: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(with_earlier_instant["low_level"][0]["id"], "sample-two");
    Ok(())
}

/// Focus validates the whole stream and trusts stored classes before legacy classification.
#[test]
fn context_focus_recency_matches_history_admission() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("focus history admission") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let stored_class_cases = [
        ("2026-08-22", "sample-two"),
        (" 2026-08-22t00:00:00.001000z ", "sample-one"),
        ("2026-08-21T12:00:00.1+05:30", "sample-one"),
        ("2026-08-21T12:00:00.100+05:30", "sample-one"),
        ("2026-08-21T12:00:00.1001+05:30", "sample-two"),
        ("\u{feff}2026-08-22T00:00:00Z\u{feff}", "sample-one"),
        ("2026-08-21T12:00:00+0530", "sample-two"),
        ("0000-02-28T00:00:00Z", "sample-one"),
        ("0000-02-29T00:00:00Z", "sample-two"),
    ];
    for (maintenance, winner, legacy, created_at) in stored_class_cases
        .into_iter()
        .map(|(timestamp, winner)| (timestamp, winner, false, "2026-08-17T00:00:00.000Z"))
        .chain([
            (
                "2026-08-22T00:00:00Z",
                "sample-one",
                true,
                "2026-08-17T00:00:00.000Z",
            ),
            ("2026-08-22", "sample-one", false, "2026-08-20"),
            (
                "2026-08-22",
                "sample-two",
                false,
                "2026-08-20T00:00:00.0001Z",
            ),
        ])
    {
        let root = tempfile::tempdir()?;
        assert!(
            oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
                .status
                .success()
        );
        let mut older = item("sample-one", "Task", "open", 2);
        older["created_at"] = json!(created_at);
        let mut newer = item("sample-two", "Task", "open", 2);
        newer["created_at"] = json!("2026-08-19T00:00:00.000Z");
        let mut middle = item("sample-z", "Task", "open", 2);
        middle["created_at"] = json!("2026-08-18T00:00:00.000Z");
        fixture(root.path(), &[older, newer, middle])?;
        let timestamp = "\u{feff}2026-08-21T00:00:00Z\u{feff}";
        let substantive = if legacy {
            json!({"ts":timestamp,"op":"comment_add","patch":[{}]})
        } else {
            json!({"ts":timestamp,"op":"update","event_class":"substantive","patch":[{}]})
        };
        let maintenance =
            json!({"ts":maintenance,"op":"update","event_class":"maintenance","patch":[]});
        fs::write(
            root.path().join(".agents/pm/history/sample-one.jsonl"),
            format!(" \u{feff}{substantive}\u{feff} \n \u{feff}{maintenance}\u{feff} \n"),
        )?;
        let args = ["context", "--limit", "1", "--json"];
        let expected = oracle(&driver, root.path(), &args)?;
        assert!(
            expected.status.success(),
            "{}",
            String::from_utf8_lossy(&expected.stderr)
        );
        let value: Value = serde_json::from_slice(&expected.stdout)?;
        assert_eq!(value["low_level"][0]["id"], winner);
        compare(&expected, &native(root.path(), &args)?, &args);
    }
    Ok(())
}

/// Configured terminal progress is ignored (the item counts under the built-in `in_progress`
/// status since 2026.12.23) and its activity stays readable despite lossy UTF-8 decoding.
#[test]
fn terminal_context_idle_uses_lossy_history_activity() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("terminal progress activity") else {
        return Ok(());
    };
    let root = tempfile::tempdir()?;
    let driver = orientation_driver(root.path(), &published)?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    let pm = root.path().join(".agents/pm");
    let settings_path = pm.join("settings.json");
    let mut settings: Value = serde_json::from_slice(&fs::read(&settings_path)?)?;
    let workflow = json!({"open_status":"open","in_progress_status":"closed"});
    settings["schema"]["workflow"] = workflow.clone();
    fs::write(settings_path, settings.to_string())?;
    fs::write(
        pm.join("schema/workflows.json"),
        json!({"workflow":workflow}).to_string(),
    )?;
    let mut row = item("sample-terminal", "Task", "in_progress", 1);
    row["created_at"] = json!("2026-08-17T00:00:00.000Z");
    row["updated_at"] = json!("2026-08-18T00:00:00.000Z");
    fixture(root.path(), &[row])?;
    let history = pm.join("history/sample-terminal.jsonl");
    let bytes = b"{\"op\":\"update\",\"ts\":\"2026-08-22T00:00:00Z\",\"event_class\":\"substantive\",\"patch\":[],\"message\":\"old \xff\"}\n";
    fs::write(&history, bytes)?;
    let args = ["context", "--json"];
    let expected = oracle(&driver, root.path(), &args)?;
    assert!(
        expected.status.success(),
        "{}",
        String::from_utf8_lossy(&expected.stderr)
    );
    let value: Value = serde_json::from_slice(&expected.stdout)?;
    assert_eq!(value["summary"]["in_progress_unowned"], 1);
    assert_eq!(
        value["summary"]["in_progress_idle"]
            .as_u64()
            .unwrap_or_default(),
        0
    );
    compare(&expected, &native(root.path(), &args)?, &args);
    assert!(
        !native(root.path(), &["history", "sample-terminal", "--json"])?
            .status
            .success()
    );
    assert_eq!(fs::read(&history)?, bytes);
    #[cfg(unix)]
    terminal_context_history_file_types(root.path(), &driver, &history, &expected)?;
    Ok(())
}

/// Context follows regular symlinks. A FIFO history of a non-terminal item is refused
/// promptly: the published CLI blocks on it, so no published output exists to compare.
#[cfg(unix)]
fn terminal_context_history_file_types(
    root: &Path,
    _driver: &Path,
    history: &Path,
    regular: &Output,
) -> TestResult {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let args = ["context", "--json"];
    let saved = root.join("retained-history.jsonl");
    fs::rename(history, &saved)?;
    std::os::unix::fs::symlink(&saved, history)?;
    compare(regular, &native(root, &args)?, &args);
    fs::remove_file(history)?;
    assert!(
        Command::new("mkfifo")
            .args(["-m", "600"])
            .arg(history)
            .status()?
            .success()
    );
    let mut child = native_invocation(root, &args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Err("context blocked on a terminal history FIFO".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let output = child.wait_with_output()?;
    assert_eq!(parity_exit::completed(output.status).code(), Some(2));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("history stream is not a regular file"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

/// Context matches the pinned SDK for date-only history and integral settings syntax.
#[test]
fn context_idle_activity_and_threshold_match_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("context idle evidence") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    for (threshold, updated, history, idle) in [
        ("600", "2026-07-01T00:00:00.000Z", Some("2026-08"), 0),
        ("72", "2026-08-18T00:00:00.000Z", Some("2026-08-22"), 0),
        (
            "72",
            "2026-08-18T00:00:00.000Z",
            Some("Sat, 22 Aug 2026 00:00:00 GMT"),
            0,
        ),
        (
            "72",
            "2026-08-18T00:00:00.000Z",
            Some("2026-08-22T00:00:00Z"),
            0,
        ),
        (
            "72",
            "2026-08-18T00:00:00.000Z",
            Some("2026-08-22T00:00Z"),
            0,
        ),
        ("72", "2026-08-18T00:00:00.000Z", Some("2026-08-18"), 1),
        (
            "72",
            "2026-08-18T00:00:00.000Z",
            Some("+002026-08-19T24:00:00.000Z"),
            0,
        ),
        (
            "72",
            "2026-08-18T00:00:00.000Z",
            Some("2026-08-20T00:00:00.000Z"),
            0,
        ),
        (
            "72",
            "2026-08-18T00:00:00.000Z",
            Some("2026-08-22T10:00:00+0530"),
            0,
        ),
        ("24", "2026-08-21T04:00:00.000Z", None, 1),
        ("24.0", "2026-08-21T04:00:00.000Z", None, 1),
        ("24e0", "2026-08-21T04:00:00.000Z", None, 1),
    ] {
        let root = tempfile::tempdir()?;
        assert!(
            oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
                .status
                .success()
        );
        let pm = root.path().join(".agents/pm");
        let settings_path = pm.join("settings.json");
        let mut settings: Value = serde_json::from_slice(&fs::read(&settings_path)?)?;
        settings["mutation_guard"]["stale_in_progress_hours"] = json!(72);
        fs::write(
            &settings_path,
            settings.to_string().replace(
                "\"stale_in_progress_hours\":72",
                &format!("\"stale_in_progress_hours\":{threshold}"),
            ),
        )?;
        let mut row = item("sample-activity", "Task", "in_progress", 1);
        row["created_at"] = json!("2026-08-17T00:00:00.000Z");
        row["updated_at"] = json!(updated);
        fixture(root.path(), &[row])?;
        if let Some(timestamp) = history {
            let record = json!({
                "op":"update", "ts":timestamp, "event_class":"substantive",
                "patch":[{"op":"replace", "path":"/metadata/title", "value":"Updated title"}]
            });
            fs::write(
                pm.join("history/sample-activity.jsonl"),
                json_lines(&[record]),
            )?;
        }
        let args = ["context", "--json"];
        let expected = oracle(&driver, root.path(), &args)?;
        assert!(
            expected.status.success(),
            "{}",
            String::from_utf8_lossy(&expected.stderr)
        );
        let value: Value = serde_json::from_slice(&expected.stdout)?;
        assert_eq!(
            value["summary"]["in_progress_idle"]
                .as_u64()
                .unwrap_or_default(),
            idle,
            "threshold {threshold}, history {history:?}"
        );
        let actual = native(root.path(), &args)?;
        compare(&expected, &actual, &args);
    }
    Ok(())
}

/// Dangling scalar parents match every read projection without modifying authoritative bytes.
#[test]
fn deps_dangling_parents_match_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("dangling parent deps") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    for (status, parent, explicit, blocker) in [
        ("open", "sample-deleted", false, ""),
        ("closed", "sample-deleted", false, ""),
        ("open", "sample-existing", false, ""),
        ("open", "sample-deleted", true, ""),
        ("open", "", false, "sample-blocker"),
        ("open", "", false, ""),
        ("open", "  SaMpLe-DeLeTeD  ", false, ""),
        ("open", "  SAMPLE-EXISTING  ", false, ""),
        ("open", "  SaMpLe-DeLeTeD  ", true, "sample-blocker"),
        ("open", "sample-absent", false, "sample-z-blocker"),
    ] {
        let root = tempfile::tempdir()?;
        assert!(
            oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
                .status
                .success()
        );
        let mut child = item("sample-child", "Task", status, 1);
        if !parent.is_empty() {
            child["parent"] = json!(parent);
        }
        if !blocker.is_empty() {
            child["blocked_by"] = json!(blocker);
        }
        if explicit {
            child["dependencies"] =
                json!([{"id":"sample-deleted","kind":"parent","created_at":CLOCK}]);
        }
        fixture(
            root.path(),
            &[child, item("sample-existing", "Feature", "open", 2)],
        )?;
        let paths = [
            "tasks/sample-child.toon",
            "tasks/sample-existing.toon",
            "history/sample-child.jsonl",
            "history/sample-existing.jsonl",
        ];
        let before: Vec<_> = paths
            .iter()
            .map(|p| fs::read(root.path().join(".agents/pm").join(p)))
            .collect::<Result<_, _>>()?;
        for projection in [vec![], vec!["--format", "graph"], vec!["--summary"]] {
            for encoding in [vec![], vec!["--json"]] {
                for bounds in [vec![], vec!["--max-depth", "0"]] {
                    let mut args = vec!["deps", "sample-child"];
                    args.extend(&projection);
                    args.extend(&encoding);
                    args.extend(&bounds);
                    let expected = oracle(&driver, root.path(), &args)?;
                    assert!(
                        expected.status.success(),
                        "{args:?}: {}",
                        String::from_utf8_lossy(&expected.stderr)
                    );
                    if projection == ["--summary"] && encoding == ["--json"] {
                        let value: Value = serde_json::from_slice(&expected.stdout)?;
                        let missing_parent = !parent.trim().is_empty()
                            && !parent.trim().eq_ignore_ascii_case("sample-existing");
                        let edges = if bounds.is_empty() {
                            usize::from(missing_parent) + usize::from(!blocker.is_empty())
                        } else {
                            0
                        };
                        assert_eq!(value["node_count"], 1 + edges);
                        assert_eq!(value["edge_count"], edges);
                        assert_eq!(value["missing_count"], edges);
                    }
                    compare(&expected, &native(root.path(), &args)?, &args);
                }
            }
        }
        let after: Vec<_> = paths
            .iter()
            .map(|p| fs::read(root.path().join(".agents/pm").join(p)))
            .collect::<Result<_, _>>()?;
        assert_eq!(after, before);
    }
    Ok(())
}
/// A sealed record cannot traverse constructor/prototype during document replay.
#[test]
fn history_reserved_patch_paths_match_oracle() -> TestResult {
    let Some(published) =
        published_cli::published_cli_or_skip("orientation reserved history paths")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    for args in [
        vec!["init", "sample-", "--defaults"],
        vec![
            "create",
            "--id",
            "sample-a",
            "--title",
            "History fixture",
            "--type",
            "Task",
            "--author",
            "fixture",
            "--create-mode",
            "progressive",
        ],
    ] {
        assert!(oracle(&driver, root.path(), &args)?.status.success());
    }
    let path = root.path().join(".agents/pm/history/sample-a.jsonl");
    let mut rows: Vec<Value> = fs::read_to_string(&path)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let hash = rows.last().ok_or("genesis")?["after_hash"].clone();
    rows.push(seal_record(json!({"op":"update","author":"fixture","ts":CLOCK,"item_hash_version":3,"before_hash":hash,"after_hash":hash,"patch":[{"op":"add","path":"/metadata/constructor","value":{}},{"op":"add","path":"/metadata/constructor/prototype","value":1}]}))?);
    fs::write(path, json_lines(&rows))?;
    let args = ["history", "sample-a", "--verify", "--strict-exit", "--json"];
    let expected = oracle(&driver, root.path(), &args)?;
    assert_eq!(expected.status.code(), Some(1));
    assert_eq!(
        serde_json::from_slice::<Value>(&expected.stdout)?["verification"]["errors"][0],
        "verify_failed:patch_apply_failed:entry_2"
    );
    compare(&expected, &native(root.path(), &args)?, &args);
    Ok(())
}
/// Numeric spellings preserve producer parsing and the complete-response budget contract.
#[test]
fn context_numeric_control_domains() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("orientation numeric controls")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    fixture(root.path(), &[item("sample-a", "Task", "open", 1)])?;
    for args in [
        vec!["context", "--limit", "4", "--token-budget", "1e3", "--json"],
        vec![
            "context",
            "--limit",
            "0x3",
            "--token_budget",
            "0x100",
            "--json",
        ],
    ] {
        compare(
            &oracle(&driver, root.path(), &args)?,
            &native(root.path(), &args)?,
            &args,
        );
    }
    Ok(())
}
/// Minimal static extension discovery matches the oracle; richer policy refuses explicitly.
#[test]
fn context_static_extension_contract() -> TestResult {
    assert!(include_str!("../docs/COMPATIBILITY.md").contains("There is no maximum age."));
    let Some(published) = published_cli::published_cli_or_skip("orientation extension health")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    fixture(root.path(), &[item("sample-a", "Task", "open", 1)])?;
    let settings_path = root.path().join(".agents/pm/settings.json");
    let mut settings: Value = serde_json::from_slice(&fs::read(&settings_path)?)?;
    settings["extensions"] = json!({"enabled":[],"disabled":[]});
    fs::write(settings_path, serde_json::to_vec(&settings)?)?;
    let path = root.path().join(".agents/pm/extensions/fixture-extension");
    fs::create_dir_all(&path)?;
    fs::write(path.join("entry.mjs"), "export function register() {}")?;
    let mut manifest = json!({"name":"fixture-extension","version":"1.0.0","entry":"entry.mjs"});
    fs::write(path.join("manifest.json"), serde_json::to_vec(&manifest)?)?;
    let args = ["context", "--limit", "1", "--json"];
    compare(
        &oracle(&driver, root.path(), &args)?,
        &native(root.path(), &args)?,
        &args,
    );
    manifest["priority"] = json!(2);
    manifest["capabilities"] = json!(["commands", "schema"]);
    for minimum in ["2026.12.6", pm_rust::COMPATIBLE_PM_VERSION, "2026.8.1"] {
        manifest["pm_min_version"] = json!(minimum);
        fs::write(path.join("manifest.json"), serde_json::to_vec(&manifest)?)?;
        compare(
            &oracle(&driver, root.path(), &args)?,
            &native(root.path(), &args)?,
            &args,
        );
    }
    // A project copy shadows global; a matching offline observation applies
    // only to its own installed revision and never triggers a network check.
    let project = root.path().join(".agents/pm");
    let global = root.path().join("synthetic-home/.pm-cli/extensions/copy");
    fs::create_dir_all(&global)?;
    fs::write(global.join("entry.mjs"), "export function register() {}")?;
    fs::write(global.join("manifest.json"), serde_json::to_vec(&manifest)?)?;
    fs::create_dir_all(project.join("runtime"))?;
    let installed = "2026-07-01T10:00:00.000Z";
    let state = json!({"version":1,"entries":[{"directory":"fixture-extension","name":"fixture-extension","scope":"project",
        "manifest_version":"1.0.0","manifest_entry":"entry.mjs","capabilities":[],"installed_at":installed,"updated_at":installed,
        "source":{"kind":"npm","input":"npm:fixture-extension","location":"fixture-extension","package":"fixture-extension","version":"1.0.0"}}]});
    fs::write(
        project.join("extensions/.managed-extensions.json"),
        state.to_string(),
    )?;
    for (checked_at, updates) in [
        ("2026-07-01T10:00:01.000Z", 1),
        ("2026-08-22T10:05:00.000Z", 1),
        ("2026-08-22T10:05:01.000Z", 0),
    ] {
        let observation = json!({"version":1,"observations":[{"name":"fixture-extension","installed_version":"1.0.0","installed_updated_at":installed,"remote_version":"1.1.0","update_available":true,"checked_at":checked_at}]});
        fs::write(
            project.join("runtime/extension-update-observations.json"),
            observation.to_string(),
        )?;
        let expected = oracle(&driver, root.path(), &args)?;
        compare(&expected, &native(root.path(), &args)?, &args);
        let response: Value = serde_json::from_slice(&expected.stdout)?;
        assert_eq!(
            response["extension_health"]["updates_available"], updates,
            "{checked_at}"
        );
        assert_eq!(
            response["extension_health"]["packages"][0]["shadowed_by"],
            "project"
        );
    }
    manifest["contributions"] = json!({});
    fs::write(path.join("manifest.json"), serde_json::to_vec(&manifest)?)?;
    let rejected = native(root.path(), &args)?;
    assert_eq!(rejected.status.code(), Some(2));
    assert_eq!(
        serde_json::from_slice::<Value>(&rejected.stderr)?["code"],
        "unsupported_native_context"
    );
    let args = ["context", "--limit", "1", "--no-extension-health", "--json"];
    compare(
        &oracle(&driver, root.path(), &args)?,
        &native(root.path(), &args)?,
        &args,
    );
    Ok(())
}
/// The locked loader sees policy before discovery and recognizes an oversized declaration.
#[test]
fn context_extension_certification_boundaries_match_published_discovery() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("extension discovery boundaries")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    fixture(root.path(), &[item("sample-a", "Task", "open", 1)])?;
    let pm_root = root.path().join(".agents/pm");
    let settings_path = pm_root.join("settings.json");
    let mut settings: Value = serde_json::from_slice(&fs::read(&settings_path)?)?;
    let discovery = || -> Result<Value, Box<dyn std::error::Error>> {
        let interpreter = PathBuf::from(
            std::env::var("PM_NODE_INTERPRETER").unwrap_or_else(|_| "node".to_owned()),
        );
        let mut command = published_cli::oracle_command(&interpreter);
        mutation_differential::isolate_environment(&mut command);
        let output = command
            .current_dir(root.path())
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/oracle/extension-discovery.mts"))
            .arg(&published.package_root)
            .arg(&pm_root)
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    };
    let refused = |args: &[&str]| -> TestResult {
        let actual = native(root.path(), args)?;
        assert_eq!(actual.status.code(), Some(2), "{args:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&actual.stderr)?["code"],
            "unsupported_native_context"
        );
        Ok(())
    };
    let full = ["context", "--json"];
    let omit = ["context", "--json", "--no-extension-health"];
    for (enabled, disabled) in [(vec!["ghost"], vec![]), (vec![], vec!["ghost"])] {
        settings["extensions"] = json!({"enabled":enabled,"disabled":disabled});
        fs::write(&settings_path, settings.to_string())?;
        assert_eq!(
            discovery()?,
            json!({"enabled":enabled,"disabled":disabled,"overrides":[]})
        );
        refused(&full)?;
        compare(
            &oracle(&driver, root.path(), &omit)?,
            &native(root.path(), &omit)?,
            &omit,
        );
    }

    settings["extensions"] = json!({"enabled":[],"disabled":[]});
    fs::write(&settings_path, settings.to_string())?;
    let package = pm_root.join("extensions/scorer");
    fs::create_dir_all(&package)?;
    fs::write(package.join("entry.mjs"), "export function register() {}")?;
    let manifest = json!({
        "name":"scorer","version":"1.0.0","entry":"entry.mjs",
        "description":"x".repeat(1 << 20),
        "contributions":{"schema_version":1,"service_overrides":["context_relevance"]}
    });
    fs::write(package.join("manifest.json"), manifest.to_string())?;
    // The published loader can inspect the complete declaration. The native
    // slice cannot, so it must refuse instead of silently using core ranking.
    assert_eq!(discovery()?["overrides"], json!(["context_relevance"]));
    refused(&full)?;
    refused(&omit)
}

/// Lexical and physical containment independently govern the published copy's status.
#[cfg(unix)]
#[test]
fn context_extension_entry_containment_matches_published_loader() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("extension entry containment")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    fixture(root.path(), &[item("sample-a", "Task", "open", 1)])?;
    let extensions = root.path().join(".agents/pm/extensions");
    let package = extensions.join("fixture");
    let sibling = extensions.join("other");
    fs::create_dir_all(&package)?;
    fs::create_dir_all(&sibling)?;
    fs::write(
        sibling.join("manifest.json"),
        r#"{"name":"fixture","version":"1.0.0","entry":"entry.mjs","priority":1}"#,
    )?;
    for directory in [&package, &sibling] {
        fs::write(directory.join("entry.mjs"), "export function register() {}")?;
    }
    std::os::unix::fs::symlink(&package, sibling.join("back"))?;
    std::os::unix::fs::symlink(&sibling, package.join("out"))?;
    let args = ["context", "--json"];
    for (entry, status) in [
        ("../other/back/entry.mjs", "degraded"),
        ("out/entry.mjs", "degraded"),
        ("unused/../entry.mjs", "ok"),
    ] {
        fs::write(
            package.join("manifest.json"),
            json!({"name":"fixture","version":"1.0.0","entry":entry,"priority":2}).to_string(),
        )?;
        let expected = oracle(&driver, root.path(), &args)?;
        assert!(
            expected.status.success(),
            "{}",
            String::from_utf8_lossy(&expected.stderr)
        );
        let health: Value = serde_json::from_slice(&expected.stdout)?;
        assert_eq!(health["extension_health"]["packages"][0]["status"], status);
        compare(&expected, &native(root.path(), &args)?, &args);
    }
    Ok(())
}

/// A schema-invalid manifest is degraded, but invalid JSON blocks certification.
#[test]
fn context_manifest_documentation_distinguishes_invalid_json() -> TestResult {
    let docs = include_str!("../docs/COMPATIBILITY.md");
    assert!(docs.contains("manifest such as `{}` produces a degraded copy"));
    assert!(
        docs.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .contains("Native context refuses invalid JSON")
    );
    let root = tempfile::tempdir()?;
    fixture(root.path(), &[item("sample-a", "Task", "open", 1)])?;
    fs::write(root.path().join(".agents/pm/settings.json"), "{}")?;
    let package = root.path().join(".agents/pm/extensions/fixture");
    fs::create_dir_all(&package)?;
    let manifest = package.join("manifest.json");
    fs::write(&manifest, "{}")?;
    let full = ["context", "--json"];
    let output = native(root.path(), &full)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let health: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        health["extension_health"]["packages"],
        json!([{"name":"fixture","scope":"project","version":null,
            "status":"degraded","update":null,"shadowed_by":null}])
    );
    fs::write(manifest, "{")?;
    for args in [&full[..], &["context", "--json", "--no-extension-health"]] {
        let output = native(root.path(), args)?;
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let refusal: Value = serde_json::from_slice(&output.stderr)?;
        assert_eq!(refusal["code"], "unsupported_native_context");
    }
    Ok(())
}

/// Absolute and same-drive relative Windows entries match the locked loader.
#[cfg(windows)]
#[test]
fn context_extension_windows_entries_match_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("Windows extension entries") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    fixture(root.path(), &[item("sample-a", "Task", "open", 1)])?;
    let package = root.path().join(".agents/pm/extensions/fixture");
    fs::create_dir_all(&package)?;
    let entry = package.join("entry.mjs");
    fs::write(&entry, "export function register() {}")?;
    let entry = entry.to_str().ok_or("extension entry path")?;
    let entry = entry.strip_prefix(r"\\?\UNC\").map_or_else(
        || entry.strip_prefix(r"\\?\").unwrap_or(entry).to_owned(),
        |share| format!(r"\\{share}"),
    );
    let [drive, b':', ..] = entry.as_bytes() else {
        return Err("Windows extension fixture must be on a drive".into());
    };
    let same_drive = char::from(drive.to_ascii_lowercase());
    let other_drive = if same_drive == 'z' { 'y' } else { 'z' };
    let args = ["context", "--json"];
    for (entry, status) in [
        (entry, "ok"),
        (format!("{same_drive}:entry.mjs"), "ok"),
        (format!(r"{same_drive}:unused\..\entry.mjs"), "ok"),
        (format!(r"{same_drive}:..\entry.mjs"), "degraded"),
        (format!("{other_drive}:entry.mjs"), "degraded"),
    ] {
        fs::write(
            package.join("manifest.json"),
            json!({"name":"fixture","version":"1.0.0","entry":entry}).to_string(),
        )?;
        let expected = oracle(&driver, root.path(), &args)?;
        assert!(
            expected.status.success(),
            "{entry}: {}",
            String::from_utf8_lossy(&expected.stderr)
        );
        let health: Value = serde_json::from_slice(&expected.stdout)?;
        assert_eq!(
            health["extension_health"]["packages"][0]["status"], status,
            "{entry}"
        );
        compare(&expected, &native(root.path(), &args)?, &args);
    }
    Ok(())
}

/// Disabled feedback is a real process setting and leaves the tracker unchanged.
#[test]
fn context_usage_disabled_is_read_only() -> TestResult {
    let root = tempfile::tempdir()?;
    fixture(root.path(), &[item("sample-a", "Task", "open", 1)])?;
    fs::write(root.path().join(".agents/pm/settings.json"), "{}")?;
    let before = fs::read(root.path().join(".agents/pm/tasks/sample-a.toon"))?;
    for global in [
        root.path().join("global").into_os_string(),
        std::ffi::OsString::new(),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pm-rust"));
        mutation_differential::isolate_environment(&mut command);
        let output = command
            .current_dir(root.path())
            .env("PM_CONTEXT_USAGE_DISABLED", "1")
            .env("PM_GLOBAL_PATH", global)
            .env("HOME", root.path().join("home"))
            .env("USERPROFILE", root.path().join("home"))
            .args(["context", "--json", "--timestamp", CLOCK])
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert_eq!(
        fs::read(root.path().join(".agents/pm/tasks/sample-a.toon"))?,
        before
    );
    assert!(!root.path().join(".agents/pm/runtime").exists());
    Ok(())
}
/// Pins both clocks so the oracle's 25 ms packing guard is independent of host scheduling.
fn orientation_driver(
    root: &Path,
    published: &published_cli::PublishedCli,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let path = write_driver(root, published)?;
    let script = fs::read_to_string(&path)?;
    fs::write(
        &path,
        format!(
            "Object.defineProperty(performance, 'now', {{value:()=>0, configurable:true}});\n{script}"
        ),
    )?;
    Ok(path)
}
/// Executes one published invocation in a synthetic fixed-clock tracker.
fn oracle(driver: &Path, root: &Path, args: &[&str]) -> Result<Output, Box<dyn std::error::Error>> {
    let mut arguments = vec![driver.to_string_lossy().into_owned()];
    arguments.extend(args.iter().map(ToString::to_string));
    let interpreter =
        PathBuf::from(std::env::var("PM_NODE_INTERPRETER").unwrap_or_else(|_| "node".to_owned()));
    let mut command = published_cli::oracle_command(&interpreter);
    mutation_differential::isolate_environment(&mut command);
    command
        .current_dir(root)
        .env("HOME", root.join("synthetic-home"))
        .env("USERPROFILE", root.join("synthetic-home"))
        .env("FIXED_CLOCK", CLOCK)
        .env("DO_NOT_TRACK", "1")
        .env("PM_TELEMETRY_DISABLED", "1")
        .env("PM_SENTRY_DISABLED", "1")
        .args(arguments);
    Ok(command.output()?)
}
/// Executes one native invocation with the same isolated application environment.
fn native(root: &Path, args: &[&str]) -> Result<Output, std::io::Error> {
    native_invocation(root, args).output()
}

/// Configures the native command for both direct execution and bounded tests.
fn native_invocation(root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pm-rust"));
    command.current_dir(root);
    mutation_differential::isolate_environment(&mut command);
    command
        .env("HOME", root.join("synthetic-home"))
        .env("USERPROFILE", root.join("synthetic-home"))
        .args(args);
    if matches!(args, ["context", ..] | ["--pm-path", _, "context", ..]) {
        command.args(["--timestamp", CLOCK]);
    }
    command
}
/// Requires exact stdout, stderr and process status, including refusal bytes.
fn compare(expected: &Output, actual: &Output, args: &[&str]) {
    assert_eq!(
        parity_exit::completed(actual.status).code(),
        parity_exit::completed(expected.status).code(),
        "{args:?}: native {} oracle {}",
        String::from_utf8_lossy(&actual.stderr),
        String::from_utf8_lossy(&expected.stderr)
    );
    // proof-behavior
    assert!(
        actual.stdout == expected.stdout,
        "{args:?}: stdout differs\nnative: {}\noracle: {}",
        String::from_utf8_lossy(&actual.stdout),
        String::from_utf8_lossy(&expected.stdout)
    );
    assert!(
        actual.stderr == expected.stderr,
        "{args:?}: stderr differs\nnative: {}\noracle: {}",
        String::from_utf8_lossy(&actual.stderr),
        String::from_utf8_lossy(&expected.stderr)
    );
}
/// Seals a synthetic retained-history proof with an independently sorted JSON digest.
fn seal_record(mut record: Value) -> Result<Value, Box<dyn std::error::Error>> {
    record
        .as_object_mut()
        .ok_or("history record must be an object")?
        .shift_remove("record_hash");
    record["record_hash_version"] = json!(1);
    record["record_hash"] = json!(sorted_json_digest(&record)?);
    Ok(record)
}

/// Hashes a fixture independently, retaining every integer digit in its JSON.
fn sorted_json_digest(value: &Value) -> Result<String, serde_json::Error> {
    let mut canonical = value.clone();
    canonical.sort_all_objects();
    Ok(sha2::Sha256::digest(serde_json::to_vec(&canonical)?)
        .iter()
        .fold(String::new(), |mut output, byte| {
            use std::fmt::Write;
            let _ = write!(output, "{byte:02x}");
            output
        }))
}
/// Serializes complete JSONL fixtures without changing any existing tracker stream.
fn json_lines(records: &[Value]) -> String {
    records.iter().fold(String::new(), |mut output, record| {
        use std::fmt::Write;
        let _ = writeln!(output, "{record}");
        output
    })
}
/// Creates authoritative TOON fixtures without replacing any SDK or storage behavior.
fn fixture(root: &Path, items: &[Value]) -> TestResult {
    fs::create_dir_all(root.join(".agents/pm/tasks"))?;
    fs::create_dir_all(root.join(".agents/pm/history"))?;
    for item in items {
        fs::write(
            root.join(format!(
                ".agents/pm/tasks/{}.toon",
                item["id"].as_str().unwrap_or_default()
            )),
            toon_format::encode_default(item)?,
        )?;
        fs::write(
            root.join(format!(
                ".agents/pm/history/{}.jsonl",
                item["id"].as_str().unwrap_or_default()
            )),
            "",
        )?;
    }
    Ok(())
}
/// Builds one valid stable metadata row for orientation fixtures.
fn item(id: &str, kind: &str, status: &str, priority: u8) -> Value {
    json!({"id":id,"title":format!("Native {id} café 🚀"),"description":"Orientation fixture","type":kind,"status":status,"priority":priority,"tags":["native"],"created_at":CLOCK,"updated_at":CLOCK,"body":""})
}

/// Builds real metadata and retained-history fixtures shared by rich orientation differentials.
fn rich_fixture(root: &Path) -> TestResult {
    let mut epic = item("sample-epic", "Epic", "in_progress", 1);
    epic["files"] = json!([{"path":"src/lib.rs"},{"path":"src/main.rs"}]);
    epic["docs"] = json!([{"path":"README.md"}]);
    epic["tests"] = json!([{"command":"cargo test"}]);
    epic["comments"] = json!([{"text":"Evidence","author":"fixture"}]);
    let mut feature = item("sample-feature", "Feature", "open", 2);
    feature["parent"] = json!("sample-epic");
    feature["files"] = json!([{"path":"src/lib.rs"}]);
    feature["assignee"] = json!("fixture-agent");
    feature["test_runs"] = json!([{"run_id":"synthetic-run","kind":"test","status":"failed","started_at":CLOCK,"finished_at":CLOCK,"recorded_at":CLOCK,"passed":3,"failed":1,"skipped":2}]);
    let mut task = item("sample-task", "Task", "in_progress", 0);
    task["parent"] = json!("sample-feature");
    task["blocked_by"] = json!("sample-blocker");
    task["blocked_reason"] = json!("Prerequisite remains open");
    task["unblock_note"] = json!("Finish prerequisite");
    task["deadline"] = json!("2026-08-23T10:00:00.000Z");
    let mut done = item("sample-done", "Task", "closed", 4);
    done["parent"] = json!("sample-feature");
    let mut blocked = item("sample-blocked", "Task", "blocked", 3);
    blocked["dependencies"] = json!([{"id":"sample-task","kind":"depends_on","created_at":CLOCK},{"id":"sample-missing","kind":"related","created_at":CLOCK}]);
    let mut prerequisite = item("sample-blocker", "Task", "open", 1);
    prerequisite["updated_at"] = json!("2026-08-01T10:00:00.000Z");
    prerequisite["order"] = json!(2);
    prerequisite["dependencies"] = json!([{"id":"sample-done","kind":"related_to"}]);
    fixture(root, &[epic, feature, task, done, blocked, prerequisite])?;
    fs::write(
        root.join(".agents/pm/history/sample-deleted.jsonl"),
        json_lines(&[
            json!({"ts":CLOCK,"author":"fixture","op":"create","message":"Synthetic retained history"}),
            json!({"ts":CLOCK,"op":"update"}),
        ]),
    )?;
    Ok(())
}
/// Every tracker alias selects current CLI initialization from an unrelated working directory.
#[test]
fn current_init_context_aliases_from_another_directory() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("context alias parity") else {
        return Ok(());
    };
    let unrelated = tempfile::tempdir()?;
    let driver = orientation_driver(unrelated.path(), &published)?;
    let tracker = tempfile::tempdir()?;
    assert!(
        oracle(&driver, tracker.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    fixture(tracker.path(), &[item("sample-root", "Task", "open", 1)])?;
    let path = tracker.path().to_str().ok_or("tracker path")?;
    let equals = format!("--path={path}");
    for format in [vec![], vec!["--json"]] {
        let mut args = vec!["context"];
        args.extend(format);
        let expected = oracle(&driver, tracker.path(), &args)?;
        assert!(expected.status.success());
        for spelling in [
            vec!["--workspace", path],
            vec![&equals],
            vec!["--pm-path", path],
        ] {
            let mut scoped = spelling;
            scoped.extend_from_slice(&args);
            scoped.extend(["--timestamp", CLOCK]);
            compare(&expected, &native(unrelated.path(), &scoped)?, &scoped);
        }
    }
    Ok(())
}

/// Rich context sections preserve hierarchy, dependencies and linked evidence.
#[test]
fn context_sections_match_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("rich native orientation") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    rich_fixture(root.path())?;
    for depth in ["brief", "standard", "deep", "full"] {
        for controls in [
            vec![],
            vec!["--limit", "0"],
            vec!["--limit", "2"],
            vec!["--limit", "3", "--token-budget", "100"],
            vec!["--no-tags"],
        ] {
            for output in [vec![], vec!["--json"]] {
                let mut args = vec!["context", "--depth", depth];
                args.extend(&controls);
                args.extend(&output);
                let runtime = root.path().join(".agents/pm/runtime");
                if runtime.exists() {
                    fs::remove_dir_all(runtime)?;
                }
                let expected = oracle(&driver, root.path(), &args)?;
                let actual = native(root.path(), &args)?;
                compare(&expected, &actual, &args);
            }
        }
        let mut cursor = None;
        for _ in 0..4 {
            let mut args = vec!["context", "--depth", depth, "--limit", "1", "--json"];
            if let Some(cursor) = cursor.as_deref() {
                args.extend(["--after", cursor]);
            }
            let expected = oracle(&driver, root.path(), &args)?;
            compare(&expected, &native(root.path(), &args)?, &args);
            cursor = serde_json::from_slice::<Value>(&expected.stdout)?["next_cursor"]
                .as_str()
                .map(ToString::to_string);
            if cursor.is_none() {
                break;
            }
        }
    }
    Ok(())
}

/// Completion preserves the oracle's IEEE rounding artifact at a mathematical half percent.
#[test]
fn context_completion_rounding_matches_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("context completion rounding")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    let mut parent = item("sample-parent", "Epic", "in_progress", 0);
    parent["title"] = json!("Completion rounding boundary");
    let mut rows = vec![parent];
    for index in 0..200 {
        let mut child = item(
            &format!("sample-child-{index:03}"),
            "Task",
            if index < 29 { "closed" } else { "open" },
            3,
        );
        child["parent"] = json!("sample-parent");
        rows.push(child);
    }
    fixture(root.path(), &rows)?;
    for output in [vec![], vec!["--json"]] {
        let mut args = vec!["context", "--depth", "deep", "--limit", "1"];
        args.extend(output);
        let expected = oracle(&driver, root.path(), &args)?;
        compare(&expected, &native(root.path(), &args)?, &args);
    }
    Ok(())
}

/// Cursor aliases serve identical pages and invalid continuations retain context refusal envelopes.
#[test]
fn context_cursor_refusals_match_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("context cursor refusals") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    fixture(
        root.path(),
        &[
            item("sample-a", "Task", "open", 1),
            item("sample-b", "Task", "open", 2),
        ],
    )?;
    let first = oracle(&driver, root.path(), &["context", "--limit", "1", "--json"])?;
    let value: Value = serde_json::from_slice(&first.stdout)?;
    let cursor = value["next_cursor"].as_str().ok_or("cursor")?;
    let expected = oracle(
        &driver,
        root.path(),
        &["context", "--limit", "1", "--after", cursor, "--json"],
    )?;
    let alias = ["context", "--limit", "1", "--cursor", cursor, "--json"];
    compare(&expected, &native(root.path(), &alias)?, &alias);
    for args in [
        vec!["context", "--after", "bad"],
        vec!["context", "--after", "bad", "--json"],
        vec!["context", "--depth", "deep", "--after", cursor, "--json"],
    ] {
        compare(
            &oracle(&driver, root.path(), &args)?,
            &native(root.path(), &args)?,
            &args,
        );
    }
    Ok(())
}

/// Deep fallback retains descendant completion and resolved blocker evidence with no active work.
#[test]
fn context_blocked_fallback_deep_matches_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("deep blocked fallback") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    let mut parent = item("sample-parent", "Epic", "blocked", 1);
    parent["blocked_by"] = json!("sample-done");
    let mut child = item("sample-child", "Task", "blocked", 0);
    child["parent"] = json!("sample-parent");
    child["blocked_by"] = json!("sample-missing");
    child["deadline"] = json!("2026-08-23T10:00:00.000Z");
    let mut done = item("sample-done", "Task", "closed", 2);
    done["parent"] = json!("sample-parent");
    fixture(root.path(), &[parent, child, done])?;
    for controls in [vec![], vec!["--limit", "1"]] {
        for output in [vec![], vec!["--json"]] {
            let mut args = vec!["context", "--depth", "deep"];
            args.extend(&controls);
            args.extend(output);
            compare(
                &oracle(&driver, root.path(), &args)?,
                &native(root.path(), &args)?,
                &args,
            );
        }
    }
    Ok(())
}
/// Relationship packets preserve bounded traversal, inverse relationships and root evidence.
#[test]
fn relationship_packets_match_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("native relationship packets")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    rich_fixture(root.path())?;
    for id in [
        "sample-epic",
        "sample-task",
        "sample-blocked",
        "SAMPLE-TASK",
    ] {
        for controls in [
            vec![],
            vec!["--summary"],
            vec!["--max-depth", "0"],
            vec!["--node-limit", "1"],
            vec!["--edge-limit", "1"],
            vec!["--token-budget", "800"],
            vec!["--direction", "incoming"],
            vec!["--direction", "outgoing", "--kind", "parent,blocks"],
        ] {
            for output in [vec![], vec!["--json"]] {
                let mut args = vec!["deps", id, "--format", "context"];
                args.extend(&controls);
                args.extend(&output);
                compare(
                    &oracle(&driver, root.path(), &args)?,
                    &native(root.path(), &args)?,
                    &args,
                );
            }
        }
    }
    let mut cursor = None;
    for _ in 0..3 {
        let mut args = vec![
            "deps",
            "sample-task",
            "--format",
            "context",
            "--node-limit",
            "1",
            "--json",
        ];
        if let Some(cursor) = cursor.as_deref() {
            args.extend(["--cursor", cursor]);
        }
        let expected = oracle(&driver, root.path(), &args)?;
        compare(&expected, &native(root.path(), &args)?, &args);
        cursor =
            serde_json::from_slice::<Value>(&expected.stdout)?["context"]["meta"]["nextCursor"]
                .as_str()
                .map(ToString::to_string);
        if cursor.is_none() {
            break;
        }
    }
    Ok(())
}
/// Plain external namespaces and colliding local IDs retain the oracle's distinct graph keys.
#[test]
fn relationship_external_namespaces_match_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("external relationship namespaces")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    for collision in [false, true] {
        let mut start = item("sample-root", "Task", "open", 1);
        start["dependencies"] = json!([
            {"id":"sample-global","kind":"related","source_kind":"global","created_at":CLOCK},
            {"id":"sample-external","kind":"blocked_by","source_kind":"external","created_at":CLOCK},
            {"id":"https://example.invalid/item","kind":"related","created_at":CLOCK},
            {"id":"github:fixture/issue","kind":"related","created_at":CLOCK},
            {"id":"sample-local","kind":"related","created_at":CLOCK}
        ]);
        let mut rows = vec![start, item("sample-local", "Task", "open", 2)];
        if collision {
            rows.push(item("sample-global", "Task", "open", 2));
            rows.push(item("sample-external", "Task", "open", 2));
        }
        fixture(root.path(), &rows)?;
        for summary in [false, true] {
            for encoding in [vec![], vec!["--json"]] {
                let mut args = vec!["deps", "sample-root", "--format", "context"];
                args.push(if summary { "--summary" } else { "--full" });
                args.extend(&encoding);
                let expected = oracle(&driver, root.path(), &args)?;
                assert!(expected.status.success());
                compare(&expected, &native(root.path(), &args)?, &args);
                if !summary && !encoding.is_empty() {
                    let parsed: Value = serde_json::from_slice(&expected.stdout)?;
                    let nodes = parsed["context"]["nodes"].as_array().ok_or("nodes")?;
                    for name in ["global", "external"] {
                        let id =
                            format!("{}sample-{name}", if collision { "external:" } else { "" });
                        let node = nodes
                            .iter()
                            .find(|node| node["id"] == id)
                            .ok_or("external node")?;
                        assert_eq!(node["status"], "external");
                        assert_eq!(node["title"], format!("[external] sample-{name}"));
                    }
                }
            }
        }
    }
    Ok(())
}

/// Packet refusal envelopes match the published alias recovery and unhandled-error contracts.
#[test]
fn relationship_packet_refusals_match_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("relationship packet refusals")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    rich_fixture(root.path())?;
    for controls in [
        vec!["--token-budget", "1"],
        vec!["--cursor", "bad"],
        vec!["--direction", "sideways"],
        vec!["--kind", "unknown"],
    ] {
        for output in [vec![], vec!["--json"]] {
            let mut args = vec!["deps", "sample-task", "--format", "context"];
            args.extend(&controls);
            args.extend(output);
            compare(
                &oracle(&driver, root.path(), &args)?,
                &native(root.path(), &args)?,
                &args,
            );
        }
    }
    Ok(())
}

/// Empty, ranked, blocked and budgeted brief context matches complete oracle bytes.
#[test]
fn context_matches_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("orientation context") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    let initialized = oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?;
    assert!(
        initialized.status.success(),
        "{}",
        String::from_utf8_lossy(&initialized.stderr)
    );
    for size in [0, 1, 12] {
        let items: Vec<_> = (0..size)
            .map(|n| {
                let mut row = item(
                    &format!("sample-{n:03}"),
                    if n % 3 == 0 { "Feature" } else { "Task" },
                    if n % 4 == 0 { "in_progress" } else { "open" },
                    n % 5,
                );
                if n > 0 {
                    row["parent"] = json!("sample-000");
                }
                row
            })
            .collect();
        fixture(root.path(), &items)?;
        for args in [
            vec!["context"],
            vec!["context", "--json"],
            vec!["context", "--depth", "deep", "--json"],
            vec!["context", "--depth", "deep"],
            vec!["context", "--depth", "standard", "--limit", "3", "--json"],
            vec!["context", "--depth", "full", "--json"],
            vec!["context", "--limit", "3"],
            vec!["context", "--limit", "3", "--json"],
            vec!["context", "--limit", "0", "--json"],
            vec![
                "context",
                "--limit",
                "10",
                "--depth",
                "brief",
                "--no-tags",
                "--json",
            ],
            vec!["context", "--limit", "4", "--token-budget", "100", "--json"],
            vec!["context", "--limit", "bad", "--json"],
            vec!["context", "--token-budget", "0", "--json"],
        ] {
            // Derived runtime caches are outside authoritative fixture data.
            let runtime = root.path().join(".agents/pm/runtime");
            if runtime.exists() {
                fs::remove_dir_all(&runtime)?;
            }
            compare(
                &oracle(&driver, root.path(), &args)?,
                &native(root.path(), &args)?,
                &args,
            );
        }
    }
    Ok(())
}
/// A scratch tracker and its fixed-clock published CLI driver.
struct RankingCacheTracker {
    root: tempfile::TempDir,
    driver: PathBuf,
    pm_root: PathBuf,
}

/// Initializes a scratch tracker with the pinned CLI's default settings.
fn ranking_cache_tracker() -> Result<Option<RankingCacheTracker>, Box<dyn std::error::Error>> {
    let Some(published) = published_cli::published_cli_or_skip("context ranking cache") else {
        return Ok(None);
    };
    let root = tempfile::tempdir()?;
    let driver = orientation_driver(root.path(), &published)?;
    let pm_root = root.path().join(".agents/pm");
    let pm_path = pm_root.to_str().ok_or("fixture tracker path")?;
    assert!(
        oracle(
            &driver,
            root.path(),
            &["--pm-path", pm_path, "init", "sample-", "--defaults"],
        )?
        .status
        .success()
    );
    Ok(Some(RankingCacheTracker {
        root,
        driver,
        pm_root,
    }))
}

/// Seeds candidates whose graph, priority and recency signals vary.
fn ranking_cache_fixture(root: &Path) -> TestResult {
    let mut parent = item("sample-parent", "Feature", "open", 2);
    parent["risk"] = json!("high");
    parent["release"] = json!("2026.08.20");
    let mut child = item("sample-child", "Task", "in_progress", 3);
    child["parent"] = json!("sample-parent");
    let mut later = item("sample-later", "Task", "open", 1);
    later["created_at"] = json!("2026-08-21T10:00:00.000Z");
    later["dependencies"] = json!([
        {"id":"sample-parent","kind":"related","created_at":CLOCK},
        {"id":"sample-child","kind":"related","created_at":CLOCK}
    ]);
    fixture(root, &[parent, child, later])?;
    fs::write(
        root.join(".agents/pm/history/sample-child.jsonl"),
        json_lines(&[json!({"op":"update","ts":"2026-08-22T11:00:00+02:00",
            "event_class":"substantive",
            "patch":[{"op":"replace","path":"/metadata/title","value":"Child"}]})]),
    )?;
    Ok(())
}

/// Ranking cache rebuilds preserve full context output and leave native storage untouched.
#[test]
fn context_ranking_cache_matches_oracle() -> TestResult {
    let Some(RankingCacheTracker {
        root,
        driver,
        pm_root,
    }) = ranking_cache_tracker()?
    else {
        return Ok(());
    };
    let pm_path = pm_root.to_str().ok_or("fixture tracker path")?;
    let args = ["--pm-path", pm_path, "context", "--json"];
    let cache = pm_root.join("runtime/context-signals-context.json");
    assert!(oracle(&driver, root.path(), &args)?.status.success());
    let stale_corpus = fs::read(&cache)?;
    ranking_cache_fixture(root.path())?;
    let seeded = oracle(&driver, root.path(), &args)?;
    assert!(seeded.status.success());
    let current = fs::read(&cache)?;
    let snapshot: Value = serde_json::from_slice(&current)?;
    assert_eq!(snapshot["signal_set_version"], 3);
    let version = |version| {
        let mut snapshot = snapshot.clone();
        snapshot["signal_set_version"] = json!(version);
        serde_json::to_vec(&snapshot)
    };
    let mut bad_fingerprint = snapshot.clone();
    bad_fingerprint["recency_evidence_fingerprint"] = json!(format!("sha256:{}", "0".repeat(64)));
    let mut stale_scan = snapshot.clone();
    stale_scan["source"] = json!("scan_fallback");
    stale_scan["source_cursor"] = json!("scan:old");
    let cases = [
        ("missing", None, false),
        ("current", Some(current), false),
        ("older", Some(version(2)?), true),
        ("newer", Some(version(4)?), true),
        ("damaged", Some(b"{damaged".to_vec()), true),
        (
            "bad fingerprint",
            Some(serde_json::to_vec(&bad_fingerprint)?),
            true,
        ),
        ("empty", Some(Vec::new()), true),
        ("stale scan", Some(serde_json::to_vec(&stale_scan)?), false),
        ("stale corpus", Some(stale_corpus), false),
    ];
    let mut outputs = Vec::new();
    for (name, bytes, invalid) in cases {
        let mut options = vec![vec!["--json"], vec![]];
        if name == "older" {
            options.push(vec!["--for", "orient", "--limit", "99", "--json"]);
        }
        for options in options {
            if let Some(bytes) = &bytes {
                fs::write(&cache, bytes)?;
            } else {
                fs::remove_file(&cache)?;
            }
            let mut args = vec!["--pm-path", pm_path, "context"];
            args.extend(options);
            let actual = native(root.path(), &args)?;
            if let Some(bytes) = &bytes {
                assert_eq!(&fs::read(&cache)?, bytes, "{name}");
            } else {
                assert!(!cache.exists(), "{name}");
            }
            let expected = oracle(&driver, root.path(), &args)?;
            assert!(expected.status.success(), "{name}");
            assert!(cache.is_file(), "{name}");
            assert_eq!(
                String::from_utf8_lossy(&expected.stdout).contains("context_signal_store_invalid"),
                invalid,
                "{name}"
            );
            outputs.push((name, args, expected, actual));
        }
    }
    for (name, mut args, expected, actual) in outputs {
        args.push(name);
        compare(&expected, &actual, &args);
    }
    Ok(())
}

/// An index that another release left in its own format does not keep the earlier scores.
fn other_index_formats_match_oracle(
    driver: &Path,
    root: &Path,
    runtime: &Path,
    args: &[&str],
) -> TestResult {
    let mut index = std::collections::BTreeMap::new();
    for entry in fs::read_dir(runtime)? {
        let path = entry?.path();
        if path.is_file() {
            index.insert(path.clone(), fs::read(&path)?);
        }
    }
    for stale in ["metadata-cache-manifest.json", "metadata-cache-delta.json"] {
        let stale = runtime.join(stale);
        let mut other: Value = serde_json::from_slice(&index[&stale])?;
        assert_eq!(other["version"], 10);
        other["version"] = json!(9);
        fs::write(&stale, serde_json::to_vec(&other)?)?;
        let actual = native(root, args)?;
        let expected = oracle(driver, root, args)?;
        let ranked: Value = serde_json::from_slice(&expected.stdout)?;
        assert_eq!(ranked["low_level"][0]["id"], "sample-one");
        compare(&expected, &actual, args);
        for (path, bytes) in &index {
            fs::write(path, bytes)?;
        }
    }
    Ok(())
}

/// A published metadata edit invalidates cached scores even when recency coordinates match.
#[test]
fn context_derived_index_delta_matches_oracle() -> TestResult {
    let Some(RankingCacheTracker {
        root,
        driver,
        pm_root,
    }) = ranking_cache_tracker()?
    else {
        return Ok(());
    };
    let pm_path = pm_root.to_str().ok_or("fixture tracker path")?;
    fixture(
        root.path(),
        &[
            item("sample-one", "Task", "open", 3),
            item("sample-two", "Task", "open", 2),
        ],
    )?;
    let args = ["--pm-path", pm_path, "context", "--json"];
    let before = oracle(&driver, root.path(), &args)?;
    assert!(before.status.success());
    let before: Value = serde_json::from_slice(&before.stdout)?;
    assert_eq!(before["low_level"][0]["id"], "sample-two");

    let runtime = pm_root.join("runtime");
    let cache = runtime.join("context-signals-context.json");
    let cached = fs::read(&cache)?;
    let snapshot: Value = serde_json::from_slice(&cached)?;
    assert_eq!(snapshot["source"], "derived_index");
    let updated = oracle(
        &driver,
        root.path(),
        &[
            "--pm-path",
            pm_path,
            "update",
            "sample-one",
            "--priority",
            "0",
        ],
    )?;
    assert!(
        updated.status.success(),
        "{}",
        String::from_utf8_lossy(&updated.stderr)
    );
    let delta: Value =
        serde_json::from_slice(&fs::read(runtime.join("metadata-cache-delta.json"))?)?;
    assert_eq!(delta["base_source_cursor"], snapshot["source_cursor"]);
    assert_ne!(delta["source_cursor"], snapshot["source_cursor"]);
    assert_eq!(fs::read(&cache)?, cached);

    other_index_formats_match_oracle(&driver, root.path(), &runtime, &args)?;

    let actual = native(root.path(), &args)?;
    assert_eq!(fs::read(&cache)?, cached);
    let expected = oracle(&driver, root.path(), &args)?;
    assert!(expected.status.success());
    let after: Value = serde_json::from_slice(&expected.stdout)?;
    assert_eq!(after["low_level"][0]["id"], "sample-one");
    assert!(after.get("warnings").is_none());
    compare(&expected, &actual, &args);

    fs::write(pm_root.join("tasks/sample-damaged.toon"), "damaged item\n")?;
    fs::write(&cache, b"{damaged")?;
    let args = [
        "--pm-path",
        pm_path,
        "context",
        "--for",
        "orient",
        "--limit",
        "99",
        "--json",
    ];
    let actual = native(root.path(), &args)?;
    assert_eq!(fs::read(&cache)?, b"{damaged");
    let expected = oracle(&driver, root.path(), &args)?;
    assert!(expected.status.success());
    let result: Value = serde_json::from_slice(&expected.stdout)?;
    assert_eq!(
        result["warnings"],
        json!([
            "context_signal_store_invalid",
            "item_list_item_read_failed:tasks/sample-damaged.toon",
            "limit_overridden_by_intent:--limit 99->3"
        ])
    );
    compare(&expected, &actual, &args);
    Ok(())
}

/// Cycles, repeated edges, missing targets and bounded graph projections match.
#[test]
fn deps_matches_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("orientation deps") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    let initialized = oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?;
    assert!(
        initialized.status.success(),
        "{}",
        String::from_utf8_lossy(&initialized.stderr)
    );
    let mut a = item("sample-a", "Task", "open", 1);
    let mut b = item("sample-b", "Task", "blocked", 2);
    let c = item("sample-c", "Task", "closed", 3);
    a["dependencies"] = json!([{"id":"sample-b","kind":"blocked_by","created_at":CLOCK},{"id":"sample-c","kind":"related","created_at":CLOCK},{"id":"sample-missing","kind":"related","created_at":CLOCK}]);
    b["dependencies"] = json!([{"id":"sample-a","kind":"related","created_at":CLOCK},{"id":"sample-c","kind":"related","created_at":CLOCK}]);
    fixture(root.path(), &[a, b, c])?;
    for args in [
        vec!["deps", "sample-a"],
        vec!["deps", "sample-a", "--json"],
        vec!["deps", "sample-a", "--format", "graph", "--json"],
        vec!["deps", "sample-a", "--summary", "--json"],
        vec!["deps", "sample-a", "--collapse", "repeated", "--json"],
        vec!["deps", "sample-a", "--max-depth", "0", "--json"],
        vec!["deps", "sample-a", "--node-limit", "2", "--json"],
        vec!["deps", "sample-a", "--edge-limit", "1", "--json"],
        vec!["deps", "sample-a", "--token-budget", "400", "--json"],
        vec!["deps", "sample-absent", "--json"],
        vec!["deps", "sample-a", "--max-depth", "bad", "--json"],
    ] {
        compare(
            &oracle(&driver, root.path(), &args)?,
            &native(root.path(), &args)?,
            &args,
        );
    }
    Ok(())
}
/// History defaults, latest-entry limits and record hash tampering retain oracle behavior.
#[test]
#[allow(clippy::too_many_lines)]
fn history_matches_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("orientation history") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    let initialized = oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?;
    assert!(
        initialized.status.success(),
        "{}",
        String::from_utf8_lossy(&initialized.stderr)
    );
    fixture(root.path(), &[])?;
    let created = oracle(
        &driver,
        root.path(),
        &[
            "create",
            "--id",
            "sample-a",
            "--title",
            "History fixture",
            "--type",
            "Task",
            "--author",
            "fixture",
            "--create-mode",
            "progressive",
        ],
    )?;
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    let changed = oracle(
        &driver,
        root.path(),
        &[
            "comment",
            "sample-a",
            "History evidence",
            "--author",
            "fixture",
        ],
    )?;
    assert!(changed.status.success());
    for args in [
        vec!["history", "sample-a"],
        vec!["history", "sample-a", "--json"],
        vec!["history", "sample-a", "--full", "--json"],
        vec!["history", "sample-a", "--limit", "1", "--json"],
        vec!["history", "sample-a", "--limit", "0", "--json"],
        vec!["history", "sample-a", "--verify", "--strict-exit", "--json"],
        vec!["history", "sample-a", "--limit", "bad", "--json"],
        vec!["history", "sample-missing", "--json"],
    ] {
        compare(
            &oracle(&driver, root.path(), &args)?,
            &native(root.path(), &args)?,
            &args,
        );
    }
    let path = root.path().join(".agents/pm/history/sample-a.jsonl");
    let raw = fs::read_to_string(&path)?;
    let mut rows: Vec<Value> = raw
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let document = pm_rust::Workspace::discover(root.path())?.get("sample-a")?;
    let comment = document
        .metadata
        .extra
        .get("comments")
        .ok_or("comment fixture")?[0]
        .clone();
    let hash = rows.last().ok_or("history fixture")?["after_hash"].clone();
    let mut tested = rows.clone();
    tested.push(seal_record(json!({"op":"update","author":"fixture","ts":CLOCK,"item_hash_version":3,"before_hash":hash,"after_hash":hash,"patch":[{"op":"test","path":"/metadata/comments/0","value":comment}]}))?);
    fs::write(&path, json_lines(&tested))?;
    let args = ["history", "sample-a", "--verify", "--strict-exit", "--json"];
    let expected = oracle(&driver, root.path(), &args)?;
    assert!(
        expected.status.success(),
        "{}",
        String::from_utf8_lossy(&expected.stdout)
    );
    compare(&expected, &native(root.path(), &args)?, &args);
    rows[0]["author"] = json!("tampered");
    fs::write(
        path,
        rows.iter().fold(String::new(), |mut output, row| {
            use std::fmt::Write;
            let _ = writeln!(output, "{row}");
            output
        }),
    )?;
    for args in [
        vec!["history", "sample-a", "--verify", "--json"],
        vec!["history", "sample-a", "--verify", "--strict-exit", "--json"],
    ] {
        compare(
            &oracle(&driver, root.path(), &args)?,
            &native(root.path(), &args)?,
            &args,
        );
    }
    let original_rows: Vec<Value> = raw
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let original = &original_rows[0];
    let mut canonical = original["patch"].clone();
    canonical.sort_all_objects();
    let patch_hash = sha2::Sha256::digest(serde_json::to_vec(&canonical)?)
        .iter()
        .fold(String::new(), |mut output, byte| {
            use std::fmt::Write;
            let _ = write!(output, "{byte:02x}");
            output
        });
    for tamper in [false, true] {
        let mut proof = json!({"before_hash":original["before_hash"],"after_hash":original["after_hash"],"item_hash_version":original["item_hash_version"],"hash_algorithm":original["hash_algorithm"],"patch_hash":patch_hash,"record_hash_version":original["record_hash_version"],"record_hash":original["record_hash"],"record":original});
        if tamper {
            proof["record"]["author"] = json!("tampered-prior-author");
        }
        let mut current = original.clone();
        current["reanchor_evidence"] = json!([proof]);
        let mut rewritten = original_rows.clone();
        rewritten[0] = seal_record(current)?;
        fs::write(
            root.path().join(".agents/pm/history/sample-a.jsonl"),
            json_lines(&rewritten),
        )?;
        let args = ["history", "sample-a", "--verify", "--strict-exit", "--json"];
        compare(
            &oracle(&driver, root.path(), &args)?,
            &native(root.path(), &args)?,
            &args,
        );
    }
    Ok(())
}

/// Writes a native-shaped genesis with independently calculated exact-integer hashes.
fn large_integer_genesis(
    root: &Path,
    history_path: &str,
    number: i64,
) -> Result<Value, Box<dyn std::error::Error>> {
    let mut document = item("sample-a", "Task", "open", 1);
    document["large_number"] = json!({"nested": [number, -number, 0.25]});
    fixture(root, std::slice::from_ref(&document))?;
    document
        .as_object_mut()
        .ok_or("item object")?
        .shift_remove("body");
    let metadata = serde_json::from_value(document.clone())?;
    let patch: Vec<_> = pm_rust::canonical_metadata_pairs(&metadata)
        .into_iter()
        .map(|(key, value)| json!({"op":"add","path":format!("/metadata/{key}"),"value":value}))
        .collect();
    let row = seal_record(json!({
        "hash_algorithm":"sha256","ts":CLOCK,"author":"fixture","author_source":"asserted",
        "op":"create","event_class":"substantive","item_hash_version":3,"message":"",
        "patch":patch,
        "before_hash":sorted_json_digest(&json!({"front_matter":{},"body":""}))?,
        "after_hash":sorted_json_digest(&json!({"front_matter":document,"body":""}))?,
    }))?;
    fs::write(
        root.join(history_path),
        json_lines(std::slice::from_ref(&row)),
    )?;
    Ok(row)
}

/// Confirms both unsigned native epochs and the implicit SHA-256 record envelope.
fn verify_earlier_integer_envelopes(
    root: &Path,
    history_path: &str,
    verify: &[&str],
    record: &Value,
) -> TestResult {
    let mut implicit_sha256 = record.clone();
    implicit_sha256
        .as_object_mut()
        .ok_or("history object")?
        .shift_remove("hash_algorithm");
    let implicit_sha256 = seal_record(implicit_sha256)?;
    let mut unsigned = implicit_sha256.clone();
    let unsigned_fields = unsigned.as_object_mut().ok_or("history object")?;
    for key in ["record_hash_version", "record_hash", "event_class"] {
        unsigned_fields.shift_remove(key);
    }
    let mut unsigned_v2 = unsigned.clone();
    unsigned_v2["item_hash_version"] = json!(2);
    for historical in [implicit_sha256, unsigned, unsigned_v2] {
        fs::write(root.join(history_path), json_lines(&[historical]))?;
        let verified = native(root, verify)?;
        assert!(
            verified.status.success(),
            "{}",
            String::from_utf8_lossy(&verified.stdout)
        );
    }
    Ok(())
}

/// Checks that strict verification identifies the rejected record envelope.
fn assert_record_hash_refusal(output: &Output, entry: usize) -> TestResult {
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout)?["verification"]["errors"][0],
        format!("verify_failed:record_hash_mismatch:entry_{entry}")
    );
    Ok(())
}

/// Legacy native digests survive a new edit, and new digests match the pinned published contract.
#[test]
fn history_verifies_legacy_native_integers_and_appends_oracle_hashes() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("history integer epochs") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let native_root = tempfile::tempdir()?;
    let published_root = tempfile::tempdir()?;
    let item_path = ".agents/pm/tasks/sample-a.toon";
    let history_path = ".agents/pm/history/sample-a.jsonl";
    let legacy_root = native_root.path();
    for root in [legacy_root, published_root.path()] {
        assert!(
            oracle(&driver, root, &["init", "sample-", "--defaults"])?
                .status
                .success()
        );
    }
    let old_record = large_integer_genesis(legacy_root, history_path, 9_007_199_254_740_993)?;
    large_integer_genesis(published_root.path(), history_path, 9_007_199_254_740_992)?;
    let verify = ["history", "sample-a", "--verify", "--strict-exit", "--json"];
    let old_item = fs::read(legacy_root.join(item_path))?;
    let old_history = fs::read(legacy_root.join(history_path))?;
    assert_record_hash_refusal(&oracle(&driver, legacy_root, &verify)?, 1)?;
    let legacy = native(legacy_root, &verify)?;
    assert!(
        legacy.status.success(),
        "{}",
        String::from_utf8_lossy(&legacy.stdout)
    );
    let legacy_verified = &serde_json::from_slice::<Value>(&legacy.stdout)?["verification"];
    assert_eq!(
        legacy_verified["current_item_hash"],
        old_record["after_hash"]
    );
    assert_eq!(fs::read(legacy_root.join(item_path))?, old_item);
    assert_eq!(fs::read(legacy_root.join(history_path))?, old_history);

    verify_earlier_integer_envelopes(legacy_root, history_path, &verify, &old_record)?;

    let mut tampered = old_record;
    let change = tampered["patch"]
        .as_array_mut()
        .and_then(|patch| {
            patch
                .iter_mut()
                .find(|row| row["path"] == "/metadata/large_number")
        })
        .ok_or("large-number patch")?;
    change["value"]["nested"][0] = json!(9_007_199_254_740_992_u64);
    fs::write(legacy_root.join(history_path), json_lines(&[tampered]))?;
    assert_record_hash_refusal(&native(legacy_root, &verify)?, 1)?;
    fs::write(legacy_root.join(history_path), &old_history)?;

    let update = [
        "update", "sample-a", "--title", "Edited", "--author", "fixture",
    ];
    let edited_oracle = oracle(&driver, published_root.path(), &update)?;
    assert!(
        edited_oracle.status.success(),
        "{}",
        String::from_utf8_lossy(&edited_oracle.stderr)
    );
    let mut native_update = update.to_vec();
    native_update.extend(["--timestamp", CLOCK]);
    let edited_native = native(legacy_root, &native_update)?;
    assert!(
        edited_native.status.success(),
        "{}",
        String::from_utf8_lossy(&edited_native.stderr)
    );

    let new_history = fs::read_to_string(legacy_root.join(history_path))?;
    assert!(new_history.as_bytes().starts_with(&old_history));
    let rows: Vec<Value> = new_history
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let published_history = fs::read_to_string(published_root.path().join(history_path))?;
    let published_new: Value =
        serde_json::from_str(published_history.lines().last().ok_or("published update")?)?;
    for key in ["before_hash", "after_hash", "record_hash"] {
        assert_eq!(
            rows[1][key], published_new[key],
            "{key} for native and published update"
        );
    }
    assert_ne!(rows[1]["before_hash"], rows[0]["after_hash"]);
    let mixed = native(legacy_root, &verify)?;
    assert!(
        mixed.status.success(),
        "{}",
        String::from_utf8_lossy(&mixed.stdout)
    );
    let verified_oracle = oracle(&driver, published_root.path(), &verify)?;
    assert!(
        verified_oracle.status.success(),
        "{}",
        String::from_utf8_lossy(&verified_oracle.stdout)
    );

    let mut tampered = rows;
    tampered[1]["author"] = json!("changed");
    fs::write(legacy_root.join(history_path), json_lines(&tampered))?;
    assert_record_hash_refusal(&native(legacy_root, &verify)?, 2)?;
    Ok(())
}

/// Parallel readers preserve authoritative bytes while an unrelated native writer commits.
#[test]
fn orientation_reads_preserve_storage_during_concurrent_writes() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("orientation concurrent reads")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    fixture(
        root.path(),
        &[
            item("sample-read", "Task", "open", 1),
            item("sample-write", "Task", "open", 2),
        ],
    )?;
    let target = root.path().join(".agents/pm/tasks/sample-read.toon");
    let history = root.path().join(".agents/pm/history/sample-read.jsonl");
    let before = (fs::read(&target)?, fs::read(&history)?);
    let result = std::thread::scope(|scope| -> Result<(), Box<dyn std::error::Error>> {
        let root_path = root.path();
        let readers: Vec<_> = ["context", "history", "deps"]
            .into_iter()
            .map(|command| {
                scope.spawn(move || {
                    for _ in 0..4 {
                        let args = if command == "context" {
                            vec![command, "--limit", "10", "--json"]
                        } else {
                            vec![command, "sample-read", "--json"]
                        };
                        let result = native(root_path, &args).map_err(|error| error.to_string())?;
                        if !result.status.success() {
                            return Err(String::from_utf8_lossy(&result.stderr).into_owned());
                        }
                        let value: Value = serde_json::from_slice(&result.stdout)
                            .map_err(|error| error.to_string())?;
                        if value.is_null() {
                            return Err("empty orientation read".to_owned());
                        }
                    }
                    Ok::<(), String>(())
                })
            })
            .collect();
        for iteration in 0..4 {
            let title = format!("Concurrent update {iteration}");
            let result = native(
                root.path(),
                &[
                    "update",
                    "sample-write",
                    "--title",
                    &title,
                    "--author",
                    "fixture",
                    "--timestamp",
                    CLOCK,
                ],
            )?;
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
        for reader in readers {
            reader
                .join()
                .map_err(|_| "reader thread failed")?
                .map_err(|error| format!("read failed: {error}"))?;
        }
        Ok(())
    });
    result?;
    assert_eq!((fs::read(target)?, fs::read(history)?), before);
    for args in [
        vec!["history", "sample-read", "--json"],
        vec!["deps", "sample-read", "--json"],
    ] {
        compare(
            &oracle(&driver, root.path(), &args)?,
            &native(root.path(), &args)?,
            &args,
        );
    }
    Ok(())
}

/// Unsupported orientation options refuse in a problem envelope without touching storage.
#[test]
fn unsupported_orientation_flags_refuse_explicitly() -> TestResult {
    let root = tempfile::tempdir()?;
    fixture(root.path(), &[])?;
    for args in [
        vec!["--json", "context"],
        vec!["context", "-x"],
        vec!["context", "extra"],
    ] {
        let result = native(root.path(), &args)?;
        assert_eq!(result.status.code(), Some(2));
    }
    for command in ["context", "history", "deps"] {
        let args = if command == "context" {
            vec![command, "--unknown"]
        } else {
            vec![command, "sample-a", "--unknown"]
        };
        let result = native(root.path(), &args)?;
        assert_eq!(result.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&result.stderr).contains("Unsupported native option"));
        let args = if command == "context" {
            vec!["--lean", command, "--json"]
        } else {
            vec!["--lean", command, "sample-a", "--json"]
        };
        let result = native(root.path(), &args)?;
        assert_eq!(result.status.code(), Some(2));
        let payload: Value = serde_json::from_slice(&result.stderr)?;
        assert_eq!(payload["code"], "unsupported_native_option");
        assert_eq!(payload["flag"], "--lean");
    }
    // Parsing must fail before workspace discovery for every deferred option.
    for (command, flags) in [
        (
            "context",
            vec![
                "--date",
                "--from",
                "--to",
                "--past",
                "--type",
                "--tag",
                "--priority",
                "--assignee",
                "--assignee-filter",
                "--sprint",
                "--release",
                "--parent",
                "--format",
                "--fields",
                "--stale-threshold",
                "--explain-ranking",
            ],
        ),
        (
            "history",
            vec![
                "--token-accounting",
                "--output-include",
                "--output-limit",
                "--output-budget",
                "--output-session",
                "--output-cursor",
                "--output-row-contract",
                "--id-only",
            ],
        ),
        ("deps", vec!["--add", "--remove"]),
    ] {
        for flag in flags {
            let mut args = vec![command];
            if command != "context" {
                args.push("sample-read");
            }
            args.extend([flag, "--json"]);
            let result = native(root.path(), &args)?;
            assert_eq!(result.status.code(), Some(2));
            assert!(result.stdout.is_empty());
            let error: Value = serde_json::from_slice(&result.stderr)?;
            assert_eq!(error["code"], "unsupported_native_option");
            assert_eq!(error["flag"], flag);
        }
    }
    Ok(())
}

/// Deferred encodings retain structured native refusals after explicit TOON support.
#[test]
fn context_deferred_format_refusals_keep_output_encoding() -> TestResult {
    let root = tempfile::tempdir()?;
    for format in ["markdown", "json", "ndjson"] {
        let args = ["context", "--format", format];
        let plain = native(root.path(), &args)?;
        assert_eq!(plain.status.code(), Some(2));
        assert!(plain.stdout.is_empty());
        if format == "json" {
            let payload: Value = serde_json::from_slice(&plain.stderr)?;
            assert_eq!(payload["code"], "unsupported_native_option");
            assert_eq!(payload["flag"], "--format");
        } else {
            assert!(
                String::from_utf8_lossy(&plain.stderr)
                    .contains("Native context does not support --format;"),
                "{args:?}"
            );
        }

        let format_arg = format!("--format={format}");
        for args in [
            ["context", "--format", format, "--json"].as_slice(),
            ["context", "--json", &format_arg].as_slice(),
        ] {
            let json = native(root.path(), args)?;
            assert_eq!(json.status.code(), Some(2));
            assert!(json.stdout.is_empty());
            let payload: Value = serde_json::from_slice(&json.stderr)?;
            assert_eq!(payload["code"], "unsupported_native_option");
            assert_eq!(payload["flag"], "--format");
        }
    }
    for (args, required) in [
        (
            ["context", "--format", "toon", "--depth"].as_slice(),
            "--depth",
        ),
        (
            ["deps", "sample-a", "--direction"].as_slice(),
            "--direction",
        ),
    ] {
        let result = native(root.path(), args)?;
        assert_eq!(result.status.code(), Some(2));
        assert!(result.stdout.is_empty());
        let stderr = std::str::from_utf8(&result.stderr)?;
        assert!(stderr.contains("a value is required"));
        assert!(stderr.contains(required), "{args:?}: {stderr}");
    }
    Ok(())
}

/// Default group caps and trusted session/feedback evidence preserve exact orientation bytes.
#[test]
fn context_group_caps_and_affinity_match_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("orientation affinity") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    let items: Vec<_> = (0..40)
        .map(|n| item(&format!("sample-{n:03}"), "Task", "in_progress", 2))
        .collect();
    fixture(root.path(), &items)?;
    let pm = root.path().join(".agents/pm");
    let settings_path = pm.join("settings.json");
    let mut settings: Value = serde_json::from_slice(&fs::read(&settings_path)?)?;
    settings["author_default"] = json!("fixture");
    fs::write(settings_path, serde_json::to_vec(&settings)?)?;
    for args in [vec!["context"], vec!["context", "--json"]] {
        let runtime = pm.join("runtime");
        if runtime.exists() {
            fs::remove_dir_all(runtime)?;
        }
        compare(
            &oracle(&driver, root.path(), &args)?,
            &native(root.path(), &args)?,
            &args,
        );
    }
    let mut open_items = items.clone();
    for item in &mut open_items {
        item["status"] = json!("open");
    }
    fixture(root.path(), &open_items)?;
    let hash = sha2::Sha256::digest(b"fixture")
        .iter()
        .fold(String::new(), |mut output, byte| {
            use std::fmt::Write;
            let _ = write!(output, "{byte:02x}");
            output
        });
    let key = format!("author-{}", &hash[..24]);
    let session = json!({"semantic_attribution":{key:{"role":"implementer","confidence":"high","topic":"fixture","rule_version":"v2","active_item_ids":["sample-008"],"focused_item_id":"sample-009","evidence":["lineage:sample-007"]}}});
    let events = [
        json!({"kind":"serve","schema_version":2,"serve_id":"fixture-serving","author":"fixture","surface":"context","at":"2026-08-21T10:00:00.000Z","rows":[{"id":"sample-006","rank":1,"included":true}]}),
        json!({"kind":"delivery","schema_version":2,"serve_id":"fixture-serving","author":"fixture","at":"2026-08-21T10:00:00.000Z","delivered_item_ids":["sample-006"]}),
        json!({"kind":"touch","author":"fixture","item_id":"sample-006","intent":"get","at":"2026-08-21T11:00:00.000Z"}),
    ];
    let ledger = events.iter().fold(String::new(), |mut output, event| {
        use std::fmt::Write;
        let _ = writeln!(output, "{event}");
        output
    });
    for args in [
        vec!["context", "--limit", "4", "--json"],
        vec![
            "context",
            "--limit",
            "4",
            "--token-budget",
            "1600",
            "--json",
        ],
    ] {
        let seed = || -> TestResult {
            let runtime = pm.join("runtime");
            if runtime.exists() {
                fs::remove_dir_all(&runtime)?;
            }
            fs::create_dir_all(&runtime)?;
            fs::write(runtime.join("session.json"), serde_json::to_vec(&session)?)?;
            fs::write(runtime.join("context-usage.jsonl"), &ledger)?;
            Ok(())
        };
        seed()?;
        let expected = oracle(&driver, root.path(), &args)?;
        seed()?;
        let actual = native(root.path(), &args)?;
        compare(&expected, &actual, &args);
    }
    Ok(())
}

/// Weekly events on closed items still consume the agenda cap before terminal filtering.
#[test]
fn context_weekly_calendar_matches_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("orientation weekly calendar")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    let mut active = item("sample-active", "Task", "open", 1);
    active["events"] = json!([{"start_at":"2026-08-19T10:00:00.000Z","end_at":"2026-08-19T10:30:00.000Z","title":"Weekly fixture","all_day":false,"timezone":"UTC","recurrence":{"freq":"weekly","interval":1,"count":8,"by_weekday":["mon","wed","fri"],"exdates":["2026-08-24T10:00:00.000Z"]}}]);
    active["reminders"] = json!([{"at":"2026-08-26T10:00:00.000Z","text":"Reminder fixture"}]);
    let mut closed = item("sample-closed", "Task", "closed", 0);
    closed["events"] = json!([{"start_at":"2026-04-10T09:00:00.000Z","end_at":"2026-04-10T09:30:00.000Z","title":"Closed weekly fixture","all_day":false,"recurrence":{"freq":"weekly","by_weekday":["fri"]}}]);
    fixture(root.path(), &[active, closed])?;
    for args in [
        vec!["context", "--limit", "10", "--json"],
        vec!["context", "--limit", "10"],
        vec!["context", "--limit", "1", "--json"],
    ] {
        let runtime = root.path().join(".agents/pm/runtime");
        if runtime.exists() {
            fs::remove_dir_all(runtime)?;
        }
        compare(
            &oracle(&driver, root.path(), &args)?,
            &native(root.path(), &args)?,
            &args,
        );
    }
    Ok(())
}

/// Captures all authoritative tracker data and the presence of each file.
fn calendar_authoritative_bytes(
    pm: &Path,
) -> std::io::Result<std::collections::BTreeMap<PathBuf, Vec<u8>>> {
    let mut files = std::collections::BTreeMap::new();
    let mut directories = vec![pm.to_owned()];
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                if directory != pm
                    || !matches!(
                        entry.file_name().to_str(),
                        Some("runtime" | "search" | "locks")
                    )
                {
                    directories.push(path);
                }
            } else {
                files.insert(path.clone(), fs::read(path)?);
            }
        }
    }
    Ok(files)
}

/// Exercises the published recurrence engine through both complete context encodings.
#[test]
#[allow(clippy::too_many_lines)]
fn context_recurrence_timezones_match_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("recurring context timezones")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    let pm = root.path().join(".agents/pm");
    let path = pm.to_str().ok_or("scratch tracker path must be UTF-8")?;
    assert!(
        oracle(
            &driver,
            root.path(),
            &["init", "sample-", "--defaults", "--pm-path", path]
        )?
        .status
        .success()
    );

    let mut focus = item("sample-focus", "Task", "open", 0);
    focus["events"] = json!([{"title":"Reference zone","start_at":"2026-08-23T00:15:00.000Z","timezone":"America/New_York"}]);
    let mut scheduled = item("sample-scheduled", "Task", "blocked", 3);
    scheduled["events"] = json!([
        {"title":"Daily offset","start_at":"2026-08-23T00:15:00.000+05:30","end_at":"2026-08-23T01:15:00.000+05:30","timezone":"Asia/Kolkata","recurrence":{"freq":" DAILY ","interval":1,"count":3,"exdates":["2026-08-22T18:45:00.000Z","2026-08-23T18:45:00.000Z"]}},
        {"title":"Daily filters","start_at":"2026-08-18T10:00:00.000Z","recurrence":{"freq":"daily","interval":2,"count":3,"until":"2026-08-26T10:00:00.000Z","by_weekday":[" FRI ","wed","fri","sun"],"by_month_day":[26,20,22,24,26]}},
        {"title":"Weekly filters","start_at":"2026-08-19T10:00:00.000Z","recurrence":{"freq":"weekly","interval":2,"count":4,"until":"2026-09-10T10:00:00.000Z","by_weekday":["fri","mon","wed"],"by_month_day":[19,21,31,2,4,9],"exdates":["2026-09-02T12:00:00.000+02:00"]}},
        {"title":"Month ends","start_at":"2026-08-31T12:30:00.000Z","recurrence":{"freq":"monthly","interval":1,"count":4,"by_month_day":[31,30],"exdates":["2026-10-30T12:30:00.000Z"]}},
        {"title":"Monthly filters","start_at":"2026-08-31T12:30:00.000Z","recurrence":{"freq":"monthly","interval":2,"count":6,"until":"2027-02-28T12:30:00.000Z","by_month_day":[29,31,28],"by_weekday":["mon","sun","sat"]}},
        {"title":"Yearly leap days","start_at":"2024-02-29T04:30:00.000Z","recurrence":{"freq":"yearly","count":3,"by_month_day":[28,29]}},
        {"title":"Yearly filters","start_at":"2024-11-03T04:29:00.000Z","recurrence":{"freq":"yearly","interval":2,"count":2,"until":"2026-11-05T04:29:00.000Z","by_weekday":["thu","sun"],"by_month_day":[1,3,5],"exdates":["2026-11-01T04:29:00.000Z"]}},
        {"title":"Fall DST","start_at":"2026-10-31T04:30:00.000Z","end_at":"2026-10-31T05:30:00.000Z","timezone":"America/New_York","recurrence":{"freq":"daily","count":4}},
        {"title":"Spring DST","start_at":"2027-03-13T04:30:00.000Z","end_at":"2027-03-13T06:30:00.000Z","timezone":"US/Eastern","recurrence":{"freq":"daily","count":4}},
        {"title":"All day","start_at":"2026-08-26T03:00:00.000Z","end_at":"2026-08-27T03:00:00.000Z","timezone":"America/St_Johns","all_day":true,"recurrence":{"freq":"daily","count":2,"by_weekday":[],"by_month_day":[],"exdates":[]}},
        {"title":"Fixed half hour","start_at":"2026-08-23T02:00:00.000Z","timezone":"-03:30"},
        {"title":"Positive fixed half hour","start_at":"2026-08-23T20:00:00.000Z","timezone":"+0530"},
        {"title":"Published legacy alias","start_at":"2026-08-24T00:15:00.000Z","timezone":"cst"},
        {"title":"Unicode minus offset","start_at":"2026-08-23T02:00:00.000Z","timezone":"−03:30"},
        {"title":"Fixed System V zone","start_at":"2026-08-23T02:00:00.000Z","timezone":"SystemV/EST5"},
        {"title":"Mail date","start_at":"Sun, 23 Aug 2026 23:30:00 -0200"},
        {"title":"Local clock","start_at":"2026-08-26T00:30:00"},
        {"title":"Unknown zone","start_at":"2026-08-24T00:15:00.000Z","timezone":" Mars/Olympus ","recurrence":{"freq":"daily","count":1}},
        {"title":"Far past yearly","start_at":"2025-09-01T09:00:00.000Z","recurrence":{"freq":"yearly"}},
        {"title":"Counted yearly","start_at":"2024-09-02T09:00:00.000Z","recurrence":{"freq":"yearly","count":4}},
        {"title":"Counted offset month","start_at":"2026-08-02T00:15:00.000+05:30","recurrence":{"freq":"monthly","count":2}},
        {"title":"Used up offset month","start_at":"2026-08-02T00:15:00.000+05:30","recurrence":{"freq":"monthly","count":1}},
        {"title":"Far past daily","start_at":"2023-11-26T10:00:00.000Z","recurrence":{"freq":"daily"}},
        {"title":"Last day","start_at":"2027-08-22T09:59:59.999Z","recurrence":{"freq":"daily"}},
        {"title":"Exclusive edge","start_at":"2027-08-22T10:00:00.000Z","recurrence":{"freq":"daily"}},
        {"title":"Too far ahead","start_at":"2027-08-23T10:00:00.000Z","recurrence":{"freq":"weekly"}},
        {"title":"One-time after window","start_at":"2028-08-23T10:00:00.000Z"},
        {"title":"Tie","start_at":"2026-08-28T00:15:00.000Z","end_at":"2026-08-28T02:15:00.000Z","recurrence":{"freq":"daily","count":1}},
        {"title":"Tie","start_at":"2026-08-28T00:15:00.000Z","end_at":"2026-08-28T01:15:00.000Z","recurrence":{"freq":"daily","count":1}},
        {"title":"Equal duration","start_at":"2026-08-24T18:45:00.000Z","end_at":"2026-08-25T00:15:00.000+05:30","recurrence":{"freq":"daily","count":2}},
        {"title":"Date only","start_at":"2026-08-27","recurrence":{"freq":"daily","count":2}},
        {"title":"\u{feff}Marked\u{feff}","start_at":"2026-08-24T10:00:00.000Z","timezone":"\u{feff}UTC","recurrence":{"freq":"\u{feff}wee\u{212a}ly","count":3,"by_weekday":["\u{feff}MON"],"until":" 2026-09-24 ","exdates":[" Mon, 31 Aug 2026 10:00:00 GMT "]}},
        {"title":"Rolled date","start_at":"2027-02-29T01:00:00Z","recurrence":{"freq":"daily","count":2}}
    ]);
    scheduled["deadline"] = json!("Tue, 25 Aug 2026 23:30:00 -0200");
    scheduled["reminders"] =
        json!([{"at":"2026-08-25","text":" Padded "},{"at":"2026-08-26","text":"\u{85}"}]);
    let mut closed = item("sample-closed", "Task", "closed", 0);
    closed["events"] = json!([{"title":"Closed event fills first slot","start_at":CLOCK,"timezone":"Pacific/Auckland","recurrence":{"freq":"monthly","count":1}}]);
    let mut items = vec![focus, scheduled, closed];
    // Date-only, offset-free and mail spellings rank by their instant.
    for (name, deadline) in [
        ("late", "2026-08-29T10:00:00.000Z"),
        ("day", "2026-08-28"),
        ("clock", "2026-08-28T12:00:00"),
        ("mail", "Thu, 27 Aug 2026 23:30:00 -0200"),
        ("soon", "2026-08-26T10:00:00.000Z"),
    ] {
        let mut due = item(&format!("sample-due-{name}"), "Task", "open", 0);
        due["deadline"] = json!(deadline);
        items.push(due);
    }
    for (name, invalid) in [
        (
            "freq",
            json!({"start_at":CLOCK,"recurrence":{"freq":"fortnightly"}}),
        ),
        (
            "start",
            json!({"start_at":"not-a-date","recurrence":{"freq":"daily"}}),
        ),
        ("end", json!({"start_at":CLOCK,"end_at":"not-a-date"})),
        (
            "until",
            json!({"start_at":CLOCK,"recurrence":{"freq":"weekly","until":"not-a-date"}}),
        ),
        (
            "until-tie",
            json!({"start_at":"2026-08-23T00:15:00.000+05:30","recurrence":{"freq":"daily","until":"2026-08-22T18:45:00.000Z"}}),
        ),
        (
            "marked-until",
            json!({"start_at":CLOCK,"recurrence":{"freq":"daily","until":"\u{feff}2026-09-24T10:00:00.000Z"}}),
        ),
        (
            "marked-exdate",
            json!({"start_at":CLOCK,"recurrence":{"freq":"daily","exdates":["\u{feff}2026-08-24T10:00:00.000Z"]}}),
        ),
        ("separator", json!({"start_at":"2026-08-23X10:00:00Z"})),
        (
            "exdate",
            json!({"start_at":CLOCK,"recurrence":{"freq":"monthly","exdates":["not-a-date"]}}),
        ),
        (
            "count",
            json!({"start_at":CLOCK,"recurrence":{"freq":"daily","count":0}}),
        ),
        (
            "weekday",
            json!({"start_at":CLOCK,"recurrence":{"freq":"weekly","by_weekday":["bad"]}}),
        ),
        (
            "month-day",
            json!({"start_at":CLOCK,"recurrence":{"freq":"yearly","by_month_day":[32]}}),
        ),
    ] {
        let mut edited = item(&format!("sample-invalid-{name}"), "Task", "open", 1);
        edited["events"] = json!([invalid, {"start_at":CLOCK,"title":"Omitted with invalid item"}]);
        items.push(edited);
    }
    for (name, field, invalid) in [
        ("deadline", "deadline", json!("not-a-date")),
        (
            "reminder",
            "reminders",
            json!([{"at":"not-a-date","text":"x"}]),
        ),
        (
            "blank-reminder",
            "reminders",
            json!([{"at":CLOCK,"text":" "}]),
        ),
        (
            "marked-reminder",
            "reminders",
            json!([{"at":CLOCK,"text":"\u{feff}"}]),
        ),
    ] {
        let mut edited = item(&format!("sample-invalid-{name}"), "Task", "open", 1);
        edited[field] = invalid;
        items.push(edited);
    }
    fixture(root.path(), &items)?;
    let authoritative = calendar_authoritative_bytes(&pm)?;

    for limit in ["50", "1"] {
        for json in [true, false] {
            let mut args = vec![
                "--pm-path",
                path,
                "context",
                "--limit",
                limit,
                "--token-budget",
                "16000",
            ];
            if json {
                args.push("--json");
            }
            let runtime = pm.join("runtime");
            if runtime.exists() {
                fs::remove_dir_all(&runtime)?;
            }
            let expected = oracle(&driver, root.path(), &args)?;
            assert!(
                expected.status.success(),
                "{}",
                String::from_utf8_lossy(&expected.stderr)
            );
            assert_eq!(calendar_authoritative_bytes(&pm)?, authoritative);
            let actual = native(root.path(), &args)?;
            assert_eq!(calendar_authoritative_bytes(&pm)?, authoritative);
            compare(&expected, &actual, &args);
            if json {
                let output: Value = serde_json::from_slice(&expected.stdout)?;
                let rows = output["agenda"]["events"]
                    .as_array()
                    .ok_or("missing agenda rows")?;
                assert_eq!(output["summary"]["total_items"], 8);
                assert_eq!(output["warnings"].as_array().map(Vec::len), Some(16));
                if limit == "1" {
                    assert!(rows.is_empty());
                } else {
                    // The series start is an excluded date (2026-08-22T18:45:00Z), and
                    // since 2026.12.26 the published calendar excludes it by instant;
                    // the three counted occurrences follow on the next three days.
                    assert!(rows.iter().any(|row| row["event_title"] == "Daily offset"
                        && row["at"] == "2026-08-24T18:45:00.000Z"
                        && row["event_end"] == "2026-08-24T19:45:00.000Z"));
                    assert!(!rows.iter().any(|row| row["event_title"] == "Daily offset"
                        && row["at"] == "2026-08-23T00:15:00.000+05:30"));
                    assert!(rows.iter().any(|row| row["event_title"] == "Reference zone"
                        && row["date"] == "2026-08-22"
                        && row["reference_only"] == true));
                    // Since 2026.12.26 the published calendar expands a series from the
                    // window's index, so the far past daily series reaches the window.
                    assert!(rows.iter().any(|row| row["event_title"] == "Far past daily"
                        && row["at"] == "2026-08-22T10:00:00.000Z"));
                    for title in [
                        "Exclusive edge",
                        "Too far ahead",
                        "Closed event fills first slot",
                    ] {
                        assert!(
                            !rows.iter().any(|row| row["event_title"] == title),
                            "{title}"
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

/// Large append-only timelines retain exact bounded projection and refusal receipts.
#[test]
fn bounded_history_and_refusals_match_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("orientation bounded history")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    for args in [
        vec!["init", "sample-", "--defaults"],
        vec![
            "create",
            "--id",
            "sample-a",
            "--title",
            "Bounded history",
            "--type",
            "Task",
            "--author",
            "fixture",
        ],
        vec![
            "update",
            "sample-a",
            "--title",
            "Bounded history",
            "--author",
            "fixture",
        ],
    ] {
        let result = oracle(&driver, root.path(), &args)?;
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let path = root.path().join(".agents/pm/history/sample-a.jsonl");
    let original = fs::read_to_string(&path)?;
    let mut entries: Vec<Value> = original
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let repeated = entries.last().cloned().ok_or("missing update record")?;
    entries.extend(std::iter::repeat_n(repeated, 300));
    fs::write(&path, json_lines(&entries))?;
    for args in [
        vec!["history", "sample-a"],
        vec!["history", "sample-a", "--json"],
        vec!["history", "sample-a", "--compact", "--json"],
        vec!["history", "sample-a", "--provenance", "--format=json"],
        vec![
            "history",
            "sample-a",
            "--provenance",
            "--output-format=json",
        ],
        vec!["history", "sample-a", "--diff", "--json"],
        vec!["history", "sample-a", "--limit", "1.9", "--json"],
        vec!["history", "sample-a", "--full", "--compact", "--json"],
        vec!["history", "sample-a", "--strict-exit", "--json"],
    ] {
        compare(
            &oracle(&driver, root.path(), &args)?,
            &native(root.path(), &args)?,
            &args,
        );
    }
    for raw in ["{broken}\n", "<<<<<<< conflict\n"] {
        fs::write(&path, raw)?;
        let args = ["history", "sample-a", "--json"];
        compare(
            &oracle(&driver, root.path(), &args)?,
            &native(root.path(), &args)?,
            &args,
        );
    }
    Ok(())
}

/// The marked-copy harness accepts identical nonzero packet statuses and still writes its receipt.
#[test]
fn real_copy_harness_accepts_matching_packet_refusals() -> TestResult {
    let Some(interpreter) = node_harness::interpreter_or_skip()? else {
        return Ok(());
    };
    let Some(published) =
        published_cli::published_cli_or_skip("matching packet refusals in harness")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    let mut start = item("sample-root", "Task", "open", 1);
    start["parent"] = json!("sample-parent");
    start["files"] = json!([{"path": "x".repeat(6000)}]);
    fixture(
        root.path(),
        &[start, item("sample-parent", "Task", "open", 2)],
    )?;
    let args = [
        "deps",
        "sample-root",
        "--format",
        "context",
        "--token-budget",
        "800",
        "--json",
    ];
    let refused = oracle(&driver, root.path(), &args)?;
    assert!(!refused.status.success());
    compare(&refused, &native(root.path(), &args)?, &args);
    fs::write(
        root.path().join(".pm-rust-read-copy"),
        "synthetic fixture\n",
    )?;
    let receipt = root.path().join("receipt.json");
    let output = interpreter
        .command()
        .arg("scripts/context-real.mts")
        .arg("--copy")
        .arg(root.path())
        .arg("--driver")
        .arg(&driver)
        .args([
            "--binary",
            env!("CARGO_BIN_EXE_pm-rust"),
            "--samples",
            "1",
            "--output",
        ])
        .arg(&receipt)
        .output()?;
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&fs::read(receipt)?)?;
    assert_eq!(result["oracle"], pm_rust::COMPATIBLE_PM_VERSION);
    assert_eq!(result["authoritative_unchanged"], true);
    assert_eq!(result["packet_roots"], 1);
    assert_eq!(result["packet_comparisons"], 11);
    assert!(result["comparisons"].as_u64().unwrap_or_default() > 11);
    Ok(())
}

/// The real-copy entry point applies the shared opt-in rule before oracle work.
#[test]
fn real_copy_harness_missing_runtime_obeys_opt_in() -> TestResult {
    let directory = tempfile::tempdir()?;
    for required in [false, true] {
        let mut child = Command::new(std::env::current_exe()?);
        child
            .args([
                "--exact",
                "real_copy_harness_accepts_matching_packet_refusals",
                "--nocapture",
            ])
            .env("PM_NODE_INTERPRETER", directory.path().join("missing-node"))
            .env("PATH", directory.path())
            .env_remove("PM_RUST_REQUIRE_PUBLISHED_CLI");
        if required {
            child.env("PM_RUST_REQUIRE_PUBLISHED_CLI", "1");
        }
        let output = child.output()?;
        assert_eq!(output.status.success(), !required);
        if !required {
            assert!(String::from_utf8_lossy(&output.stdout).contains("skip: Node harness"));
        }
    }
    Ok(())
}

/// Both packet budget floors retain the previous useful result in the pinned published CLI.
#[test]
fn relationship_root_evidence_floor_retains_oracle_parity() -> TestResult {
    let Some(published) =
        published_cli::published_cli_or_skip("root evidence rendered-budget floor")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    fixture(root.path(), &[item("sample-root", "Task", "open", 1)])?;
    for encoding in [vec![], vec!["--json"]] {
        let mut args = vec![
            "deps",
            "sample-root",
            "--format",
            "context",
            "--token-budget",
            "100",
        ];
        args.extend(&encoding);
        let expected = oracle(&driver, root.path(), &args)?;
        assert_eq!(expected.status.code(), Some(2));
        compare(&expected, &native(root.path(), &args)?, &args);
        if !encoding.is_empty() {
            let refusal: Value = serde_json::from_slice(&expected.stderr)?;
            let retry = refusal["recovery"]["suggested_retry_args"]
                .as_array()
                .ok_or("missing verified retry")?
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>();
            let delivered = oracle(&driver, root.path(), &retry)?;
            assert!(delivered.status.success());
            compare(&delivered, &native(root.path(), &retry)?, &retry);
            let output: Value = serde_json::from_slice(&delivered.stdout)?;
            assert!(
                output["context"]["meta"]["usedTokens"]
                    .as_u64()
                    .ok_or("used tokens")?
                    <= refusal["recovery"]["token_budget"]["feasible_tokens"]
                        .as_u64()
                        .ok_or("feasible tokens")?
            );
        }
    }
    Ok(())
}

/// Huge delivery controls keep budget refusal and verified recovery bounded and exact.
#[test]
fn relationship_large_edge_limit_finishes_at_budget_floor() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("bounded packet reference retries")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    for missing in [false, true] {
        let mut row = item("sample-root", "Task", "open", 1);
        if missing {
            row["dependencies"] = json!([
                {"id":"sample-missing","kind":"related","created_at":CLOCK},
                {"id":"sample-missing","kind":"related","created_at":CLOCK}
            ]);
        }
        fixture(root.path(), &[row])?;
        for encoding in [vec![], vec!["--json"]] {
            for limit in [None, Some("1000000000"), Some("9007199254740991")] {
                let mut args = vec![
                    "deps",
                    "sample-root",
                    "--format",
                    "context",
                    "--token-budget",
                    if missing { "300" } else { "100" },
                ];
                args.extend(&encoding);
                if let Some(limit) = limit {
                    args.extend(["--edge-limit", limit]);
                }
                let expected = oracle(&driver, root.path(), &args)?;
                assert_eq!(expected.status.code(), Some(2));
                let mut command = Command::new(env!("CARGO_BIN_EXE_pm-rust"));
                mutation_differential::isolate_environment(&mut command);
                command
                    .current_dir(root.path())
                    .env("HOME", root.path().join("synthetic-home"))
                    .env("USERPROFILE", root.path().join("synthetic-home"))
                    .args(&args);
                let actual = assert_cmd::Command::from_std(command)
                    .timeout(std::time::Duration::from_secs(5))
                    .output()?;
                compare(&expected, &actual, &args);
            }
        }
    }
    Ok(())
}

/// Reference count caps preserve complete oracle bytes under kind, depth and delivery filters.
#[test]
fn relationship_reference_limits_match_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("filtered packet reference limits")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    let mut start = item("sample-root", "Task", "open", 1);
    start["parent"] = json!("sample-parent");
    start["dependencies"] = json!([
        {"id":"sample-missing","kind":"related_to","created_at":CLOCK},
        {"id":"sample-missing","kind":"related_to","created_at":CLOCK},
        {"id":"sample-other","kind":"blocked_by","created_at":CLOCK}
    ]);
    let mut unrelated = item("sample-unrelated", "Task", "closed", 2);
    unrelated["parent"] = json!("sample-unreachable");
    fixture(root.path(), &[start, unrelated])?;
    for controls in [
        vec![],
        vec!["--kind", "child"],
        vec!["--direction", "incoming"],
        vec!["--max-depth", "0"],
        vec!["--summary"],
    ] {
        for (limit, budget) in [("1", "300"), ("2", "1200"), ("40", "300")] {
            for encoding in [vec![], vec!["--json"]] {
                let mut args = vec![
                    "deps",
                    "sample-root",
                    "--format",
                    "context",
                    "--edge-limit",
                    limit,
                    "--token-budget",
                    budget,
                ];
                args.extend(&controls);
                args.extend(&encoding);
                compare(
                    &oracle(&driver, root.path(), &args)?,
                    &native(root.path(), &args)?,
                    &args,
                );
            }
        }
    }
    Ok(())
}

/// GH-1511 keeps blocked active rows inside the same bounded window as other focus rows.
#[test]
fn blocked_focus_cursor_pages_match_october_21_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("blocked focus pages") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    let first = item("sample-one", "Feature", "open", 1);
    let mut blocked = item("sample-two", "Task", "open", 2);
    blocked["blocked_by"] = json!("sample-missing");
    let third = item("sample-three", "Feature", "open", 3);
    fixture(root.path(), &[first, blocked, third])?;
    let mut cursor = None::<String>;
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..3 {
        let mut args = vec!["context", "--limit", "1", "--json", "--no-extension-health"];
        if let Some(cursor) = &cursor {
            args.extend(["--after", cursor]);
        }
        let expected = oracle(&driver, root.path(), &args)?;
        assert!(
            expected.status.success(),
            "{}",
            String::from_utf8_lossy(&expected.stderr)
        );
        compare(&expected, &native(root.path(), &args)?, &args);
        let page: Value = serde_json::from_slice(&expected.stdout)?;
        let rows = page["high_level"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(page["low_level"].as_array().into_iter().flatten())
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), 1);
        assert!(seen.insert(rows[0]["id"].as_str().ok_or("id")?.to_owned()));
        cursor = page["next_cursor"].as_str().map(str::to_owned);
    }
    assert_eq!(seen.len(), 3);
    assert!(cursor.is_none());
    Ok(())
}

/// Padded inverse blocker IDs retain the published context classification.
#[test]
fn padded_inverse_blockers_match_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("padded inverse blockers") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    for id in ["sample-root", " sample-root ", " SAMPLE-ROOT "] {
        let start = item("sample-root", "Task", "blocked", 1);
        let mut inverse = item("sample-inverse", "Task", "open", 2);
        inverse["dependencies"] = json!([{"id":id,"kind":"blocks","created_at":CLOCK}]);
        fixture(root.path(), &[start, inverse])?;
        let args = ["context", "--depth", "deep", "--json"];
        // Refresh the oracle signal cache after replacing fixture metadata.
        assert!(oracle(&driver, root.path(), &args)?.status.success());
        let expected = oracle(&driver, root.path(), &args)?;
        assert!(
            expected.status.success(),
            "{}",
            String::from_utf8_lossy(&expected.stderr)
        );

        let document: Value = serde_json::from_slice(&expected.stdout)?;
        assert_eq!(document["blockers"][0]["blocked_by"], "sample-inverse");
        compare(&expected, &native(root.path(), &args)?, &args);
    }
    Ok(())
}

/// Scoped string-only history recovery matches the published bootstrap path and JSON mode.
#[test]
fn scoped_history_retry_matches_published_bytes() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("scoped history retry") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    fixture(root.path(), &[item("sample-one", "Task", "open", 1)])?;
    let args = [
        "--pm-path",
        ".agents/pm",
        "history",
        "sample-one",
        "--strict-exit",
        "--json",
    ];
    let expected = oracle(&driver, root.path(), &args)?;
    let actual = native(root.path(), &args)?;
    compare(&expected, &actual, &args);
    let value: Value = serde_json::from_slice(&actual.stderr)?;
    assert_eq!(
        value["recovery"]["suggested_retry"],
        "pm --pm-path .agents/pm history sample-one --strict-exit --json --verify"
    );
    Ok(())
}

/// Activity uses instants across fractional widths and excludes the exact window boundary.
#[test]
fn activity_mixed_fractional_precision_matches_published_bytes() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("mixed precision activity") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    let now = "2026-08-22T10:00:00.500Z";
    fs::write(
        &driver,
        format!(
            "process.env.FIXED_CLOCK = {now:?};\n{}",
            fs::read_to_string(&driver)?
        ),
    )?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    let rows = [
        item("sample-early", "Task", "open", 1),
        item("sample-later", "Task", "open", 1),
        item("sample-exact", "Task", "open", 1),
    ];
    fixture(root.path(), &rows)?;
    for (id, ts) in [
        ("sample-early", "2026-08-22T10:00:00Z"),
        ("sample-later", "2026-08-22T10:00:00.250Z"),
        ("sample-exact", now),
    ] {
        fs::write(
            root.path().join(format!(".agents/pm/history/{id}.jsonl")),
            format!(
                "{}\n",
                json!({"ts":ts,"op":"update","author":"fixture-agent"})
            ),
        )?;
    }
    let args = [
        "context",
        "--depth",
        "standard",
        "--json",
        "--no-extension-health",
    ];
    let expected = oracle(&driver, root.path(), &args)?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_pm-rust"));
    mutation_differential::isolate_environment(&mut command);
    let actual = command
        .current_dir(root.path())
        .args(args)
        .args(["--timestamp", now])
        .env("HOME", root.path().join("synthetic-home"))
        .env("USERPROFILE", root.path().join("synthetic-home"))
        .output()?;
    compare(&expected, &actual, &args);
    let value: Value = serde_json::from_slice(&actual.stdout)?;
    assert_eq!(
        value["activity"]
            .as_array()
            .ok_or("activity")?
            .iter()
            .map(|row| row["id"].clone())
            .collect::<Vec<_>>(),
        vec![json!("sample-early"), json!("sample-later")]
    );
    Ok(())
}

/// Invalid clock cutoffs refuse like the oracle; equivalent RFC 3339 offsets keep real activity.
#[test]
fn context_cutoff_validation_matches_published_clock_refusal() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("context cutoff validation") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    fixture(root.path(), &[item("sample-one", "Task", "open", 1)])?;
    let history = root.path().join(".agents/pm/history/sample-one.jsonl");
    fs::write(
        &history,
        format!(
            "{}\n{}\n",
            json!({"ts":"2026-08-22T09:59:59Z","op":"update","author":"fixture-agent"}),
            json!({"ts":CLOCK,"op":"update","author":"fixture-agent"})
        ),
    )?;
    let before = fs::read(&history)?;
    let invalid_driver = scratch.path().join("invalid-clock.mjs");
    fs::write(
        &invalid_driver,
        format!(
            "import {{pathToFileURL}} from 'node:url'; const OriginalDate=Date; globalThis.Date=class extends OriginalDate {{constructor(...args){{args.length?super(...args):super(Number.NaN)}} static now(){{return Date.parse({clock});}}}}; process.argv=[process.argv[0],'pm',...process.argv.slice(2)]; await import(pathToFileURL({entry}));",
            clock = serde_json::to_string(CLOCK)?,
            entry = serde_json::to_string(&published.entry)?
        ),
    )?;
    for json_output in [false, true] {
        let mut args = vec!["context", "--depth", "standard"];
        if json_output {
            args.push("--json");
        }
        let expected = oracle(&invalid_driver, root.path(), &args)?;
        assert_eq!(expected.status.code(), Some(1));
        for cutoff in ["", "invalid", "2026-02-30T10:00:00Z", "2026-08-22"] {
            let mut command = Command::new(env!("CARGO_BIN_EXE_pm-rust"));
            mutation_differential::isolate_environment(&mut command);
            let actual = command
                .current_dir(root.path())
                .args(&args)
                .args(["--timestamp", cutoff])
                .output()?;
            compare(&expected, &actual, &args);
            assert_eq!(fs::read(&history)?, before);
        }
    }
    let args = [
        "context",
        "--depth",
        "standard",
        "--json",
        "--no-extension-health",
    ];
    let expected = oracle(&driver, root.path(), &args)?;
    assert!(expected.status.success());
    let expected: Value = serde_json::from_slice(&expected.stdout)?;
    let workspace = pm_rust::Workspace::discover(root.path())?;
    for cutoff in [
        CLOCK,
        "2026-08-22T12:00:00+02:00",
        "2026-08-22T05:00:00-05:00",
    ] {
        let actual = workspace.context(
            &pm_rust::ContextOptions {
                depth: Some("standard".to_owned()),
                no_extension_health: true,
                ..Default::default()
            },
            cutoff,
        )?;
        assert_eq!(actual["now"], cutoff);
        assert_eq!(actual["activity"], expected["activity"]);
        assert_eq!(actual["activity"].as_array().map(Vec::len), Some(1));
        assert_eq!(fs::read(&history)?, before);
    }
    Ok(())
}

/// Pins the published missing-reference receipt gap until its coupled budget contract changes.
#[test]
fn round10_shortened_reference_receipt_matches_published_gap() -> TestResult {
    let published = published_cli::published_cli_or_skip("missing-reference receipt parity");
    let scratch = tempfile::tempdir()?;
    let driver = published
        .as_ref()
        .map(|cli| orientation_driver(scratch.path(), cli))
        .transpose()?;
    let root = tempfile::tempdir()?;
    fs::create_dir_all(root.path().join(".agents/pm"))?;
    fs::write(
        root.path().join(".agents/pm/settings.json"),
        include_bytes!("fixtures/list-settings.json"),
    )?;
    let mut start = item("sample-root", "Task", "open", 1);
    start["parent"] = json!("sample-parent");
    start["dependencies"] = json!([
        {"id":"sample-missing","kind":"related_to","created_at":CLOCK},
        {"id":"sample-other","kind":"blocked_by","created_at":CLOCK}
    ]);
    fixture(root.path(), &[start])?;
    let mut observed = false;
    for budget in (250..=1500).step_by(25) {
        let budget = budget.to_string();
        let args = [
            "deps",
            "sample-root",
            "--format",
            "context",
            "--edge-limit",
            "40",
            "--token-budget",
            &budget,
            "--json",
        ];
        let actual = native(root.path(), &args)?;
        if let Some(driver) = &driver {
            compare(&oracle(driver, root.path(), &args)?, &actual, &args);
        }
        if actual.status.success() {
            let packet: Value = serde_json::from_slice(&actual.stdout)?;
            let returned = packet["missing_references"]
                .as_array()
                .ok_or("references")?
                .len() as u64;
            if packet["missing_reference_count"].as_u64().ok_or("count")? > returned
                && packet["context"]["meta"]["truncated"] == false
            {
                assert_eq!(packet["omission_receipt"]["has_omissions"], false);
                observed = true;
                break;
            }
        }
    }
    assert!(
        observed,
        "must exercise shortened references with an untruncated packet"
    );
    for summary in [false, true] {
        let mut args = vec![
            "deps",
            "sample-root",
            "--format",
            "context",
            "--token-budget",
            "5000",
            "--json",
        ];
        if summary {
            args.push("--summary");
        }
        let actual = native(root.path(), &args)?;
        assert!(actual.status.success());
        if let Some(driver) = &driver {
            compare(&oracle(driver, root.path(), &args)?, &actual, &args);
        }
        let packet: Value = serde_json::from_slice(&actual.stdout)?;
        if summary {
            assert!(packet.get("missing_references").is_none());
        } else {
            assert_eq!(
                packet["missing_reference_count"].as_u64(),
                packet["missing_references"]
                    .as_array()
                    .map(|r| r.len() as u64)
            );
        }
    }
    Ok(())
}

/// A delimiter accepted as a numeric option value does not hide the following JSON flag.
#[test]
fn round12_hyphen_value_json_refusal_contract() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("hyphen numeric argument") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    fixture(root.path(), &[])?;
    let args = ["context", "--limit", "--", "--json"];
    let actual = native(root.path(), &args)?;
    assert_eq!(actual.status.code(), Some(2));
    let refusal: Value = serde_json::from_slice(&actual.stderr)?;
    assert_eq!(refusal["code"], "invalid_argument_value");
    assert_eq!(refusal["refusal"]["rejected_value"], "--");
    // Commander treats this delimiter differently; it does not render the native numeric refusal.
    let expected = oracle(&driver, root.path(), &args)?;
    assert_eq!(expected.status.code(), Some(2));
    assert!(String::from_utf8(expected.stderr)?.contains("Unknown option --json"));
    let allowed = ["context", "--limit", "1", "--json"];
    compare(
        &oracle(&driver, root.path(), &allowed)?,
        &native(root.path(), &allowed)?,
        &allowed,
    );
    Ok(())
}

/// Repeated format flags use the same final format for published/native refusals.
#[test]
fn round14_repeated_output_formats_match_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("repeated output format") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    fixture(root.path(), &[item("sample-cli", "Task", "open", 1)])?;
    for formats in [["toon", "json"], ["json", "toon"]] {
        let args = [
            "deps",
            "sample-cli",
            "--output-format",
            formats[0],
            "--output-format",
            formats[1],
            "--format",
            "bogus",
        ];
        compare(
            &oracle(&driver, root.path(), &args)?,
            &native(root.path(), &args)?,
            &args,
        );
    }
    Ok(())
}

/// Both core intents use the locked oracle in a non-git workspace.
#[test]
fn core_context_intents_match_published_wire() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("native core context intents")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    rich_fixture(root.path())?;
    let path = root.path().join(".agents/pm/settings.json");
    let settings = fs::read(&path)?;
    for intent in ["orient", "handoff"] {
        for controls in [
            &[][..],
            &["--limit", "1"],
            &["--section", "activity", "--activity-limit", "0"],
            &["--token-budget", "256"],
            &["--token-budget", "1.5"],
            &["--token-budget", "5000"],
        ] {
            for encoding in [&[][..], &["--json"]] {
                let mut args = vec!["context", "--for", intent];
                args.extend_from_slice(controls);
                args.extend_from_slice(encoding);
                let expected = oracle(&driver, root.path(), &args)?;
                assert_eq!(
                    fs::read(&path)?,
                    settings,
                    "oracle wrote settings for {args:?}"
                );
                let actual = native(root.path(), &args)?;
                compare(&expected, &actual, &args);
                assert_eq!(
                    fs::read(&path)?,
                    settings,
                    "native wrote settings for {args:?}"
                );
            }
        }
    }
    assert!(!root.path().join(".git").exists());
    Ok(())
}

/// ECMAScript whitespace is accepted or refused in the same places as the published CLI.
#[test]
fn context_control_whitespace_matches_current_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("context control whitespace") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    for (flag, value, code) in [
        ("--for", "\u{feff}ORIENT\u{2003}", 0),
        ("--activity-limit", "\u{feff}1", 0),
        ("--activity-limit", "\u{0085}1", 2),
        ("--section", "\u{0085}activity", 2),
        ("--activity-limit", "one\ttwo\r\nthree\nfour", 2),
    ] {
        for encoding in [&[][..], &["--json"]] {
            let mut args = vec!["context", flag, value];
            args.extend(encoding);
            let expected = oracle(&driver, root.path(), &args)?;
            assert_eq!(expected.status.code(), Some(code));
            compare(&expected, &native(root.path(), &args)?, &args);
        }
    }
    // Windows file names cannot hold these characters.
    if cfg!(unix) {
        let tracker = "tracker\twith\r\ncharacters";
        assert!(
            oracle(
                &driver,
                root.path(),
                &["--pm-path", tracker, "init", "sample-", "--defaults"]
            )?
            .status
            .success()
        );
        for encoding in [&[][..], &["--json"]] {
            let mut args = vec!["--pm-path", tracker, "context", "--activity-limit", "x"];
            args.extend(encoding);
            let expected = oracle(&driver, root.path(), &args)?;
            assert_eq!(expected.status.code(), Some(2));
            compare(&expected, &native(root.path(), &args)?, &args);
        }
    }
    Ok(())
}

/// Parser refusals retain settings warnings from the argument-selected tracker.
#[test]
fn split_context_parser_warning_and_path_value_roles() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("context refusal argument roles")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    for flag in ["--activity-limit", "--max-items", "--token_budget"] {
        for encoding in [&[][..], &["--json"]] {
            let mut args = vec!["context", flag, "--path"];
            args.extend_from_slice(encoding);
            let expected = oracle(&driver, root.path(), &args)?;
            assert_eq!(expected.status.code(), Some(2));
            // proof-behavior
            compare(&expected, &native(root.path(), &args)?, &args);
        }
    }

    let path = root.path().join(".agents/pm/settings.json");
    let mut settings: Value = serde_json::from_slice(&fs::read(&path)?)?;
    settings["context"]["activity_limit"] = json!(0);
    let bytes = serde_json::to_vec_pretty(&settings)?;
    fs::write(&path, &bytes)?;
    let plain = tempfile::tempdir()?;
    let selected = format!("--path={}", root.path().display());
    for args in [
        vec![selected.as_str(), "context", "--output-cursor", " "],
        vec![
            selected.as_str(),
            "context",
            "--output-cursor",
            " ",
            "--json",
        ],
    ] {
        let refusal = native(plain.path(), &args)?;
        assert_eq!(refusal.status.code(), Some(2));
        if args.last() == Some(&"--json") {
            let payload: Value = serde_json::from_slice(&refusal.stderr)?;
            // proof-behavior
            assert_eq!(payload["warnings"], json!(["settings_read_invalid_schema"]));
            assert_eq!(payload["code"], "unsupported_native_option");
        } else {
            // proof-behavior
            assert!(
                String::from_utf8_lossy(&refusal.stderr)
                    .starts_with("[pm] warning: settings_read_invalid_schema",)
            );
        }
        assert_eq!(fs::read(&path)?, bytes);
    }
    Ok(())
}

/// The documentation distinguishes the omission ceiling from the feasibility comparison.
#[test]
fn context_intent_omission_documentation() {
    let docs = include_str!("../docs/NATIVE_CONTEXT_INTENTS.md")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    for rule in [
        "omits the packet only if it exceeds the effective token budget",
        "`declaration_feasible` field compares the packet against the built-in declared token budget",
        "override can deliver the packet even when `declaration_feasible` is false",
    ] {
        // proof-behavior
        assert!(docs.contains(rule), "missing documented rule: {rule}");
    }
}

/// An intent omits at the effective ceiling, independently of declaration feasibility.
#[test]
fn context_intent_omission_uses_effective_budget() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("context intent omission") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    fixture(root.path(), &context_intent_items())?;
    for (budget, feasible, omitted) in [("800", true, true), ("10000", false, false)] {
        let args = [
            "context",
            "--for",
            "handoff",
            "--token-budget",
            budget,
            "--json",
        ];
        let oracle = oracle(&driver, root.path(), &args)?;
        let native = native(root.path(), &args)?;
        compare(&oracle, &native, &args);
        for (cli, output) in [("oracle", oracle), ("native", native)] {
            assert!(
                !output.stdout.is_empty(),
                "{cli}, budget {budget}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let result: Value = serde_json::from_slice(&output.stdout)?;
            assert_eq!(
                result["context_intent"]["declaration_feasible"], feasible,
                "{cli}"
            );
            assert_eq!(result["context_intent"]["result_omitted"], omitted, "{cli}");
            if omitted {
                assert_eq!(
                    result["budget_exceeded"]["reason"], "effective_budget_infeasible",
                    "{cli}"
                );
            } else {
                assert!(
                    result["low_level"]
                        .as_array()
                        .is_some_and(|rows| !rows.is_empty()),
                    "{cli}"
                );
            }
        }
    }
    Ok(())
}

/// Recreates the long-title corpus from the original 800-token reproduction.
fn context_intent_items() -> Vec<Value> {
    (0..35)
        .map(|index| {
            let mut row = item(&format!("sample-{index:03}"), "Task", "open", 1);
            row["title"] = json!(format!(
                "Fixture work item {index} {}",
                "retained context evidence ".repeat(9)
            ));
            row
        })
        .collect()
}

/// Seeds the issue fixture and a second workspace that can exceed the declared budget.
fn context_intent_fixtures(driver: &Path, basic: &Path, activity: &Path) -> TestResult {
    let items = context_intent_items();
    for root in [basic, activity] {
        assert!(
            oracle(driver, root, &["init", "sample-", "--defaults"])?
                .status
                .success()
        );
        fixture(root, &items)?;
    }
    let history: Vec<_> = (0..100)
        .map(|index| json!({"ts":"2026-08-21T10:00:00.000Z","op":"update","author":"fixture","message":format!("Retained evidence row {index}")}))
        .collect();
    fs::write(
        activity.join(".agents/pm/history/sample-deleted.jsonl"),
        json_lines(&history),
    )?;
    Ok(())
}

/// Matches both streams and the exit status across declaration and override receipts.
#[test]
fn context_intent_receipts_match_published_status_and_bytes() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("context intent exit status") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let basic = tempfile::tempdir()?;
    let activity = tempfile::tempdir()?;
    context_intent_fixtures(&driver, basic.path(), activity.path())?;

    let effective = Some("effective_budget_infeasible");
    let declared = Some("declared_budget_infeasible");
    let requested = Some("requested_budget_infeasible");
    for intent in ["handoff", "orient"] {
        let cases = [
            (
                basic.path(),
                &["--token-budget", "800"][..],
                None,
                effective,
            ),
            (basic.path(), &[], None, None),
            (basic.path(), &["--token-budget", "10000"], None, None),
            (
                activity.path(),
                &["--activity-limit", "100"],
                declared.filter(|_| intent == "handoff"),
                declared,
            ),
            (
                basic.path(),
                &["--token-budget", "500"],
                effective,
                effective,
            ),
            (
                basic.path(),
                &["--token-budget", "256"],
                requested,
                requested,
            ),
        ];
        for (root, controls, toon_reason, json_reason) in cases {
            for (format, reason) in [
                (&[][..], toon_reason),
                (&["--json"], json_reason),
                (&["--format", "toon"], toon_reason),
            ] {
                let mut args = vec!["context", "--for", intent];
                args.extend_from_slice(controls);
                args.extend_from_slice(format);
                let expected = oracle(&driver, root, &args)?;
                let actual = native(root, &args)?;
                assert_eq!(
                    expected.status.code(),
                    Some(if reason.is_some() { 2 } else { 0 }),
                    "{args:?}: oracle exit"
                );
                compare(&expected, &actual, &args);
                let result: Value = if format == ["--json"] {
                    serde_json::from_slice(&expected.stdout)?
                } else {
                    toon_format::decode_default(std::str::from_utf8(&expected.stdout)?)?
                };
                assert_eq!(
                    result["budget_exceeded"]["reason"]
                        .as_str()
                        .or_else(|| { result["output_budget_exceeded"]["reason"].as_str() }),
                    reason,
                    "{args:?}: omission reason"
                );
                if controls == ["--token-budget", "10000"] {
                    assert_eq!(
                        result["context_intent"]["declaration_feasible"],
                        intent != "handoff" || format != ["--json"],
                        "{args:?}: declaration feasibility after increasing budget"
                    );
                }
            }
        }
    }

    let conflict = ["context", "--for", "orient", "--format", "toon", "--json"];
    compare(
        &oracle(&driver, basic.path(), &conflict)?,
        &native(basic.path(), &conflict)?,
        &conflict,
    );
    Ok(())
}

/// Omitted continuations keep their full receipts and settings warnings are delivered once.
#[test]
fn context_intent_continuation_and_warning_receipts_match_published() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("context intent refusal delivery")
    else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let basic = tempfile::tempdir()?;
    let activity = tempfile::tempdir()?;
    context_intent_fixtures(&driver, basic.path(), activity.path())?;
    let path = basic.path().join(".agents/pm/settings.json");
    let mut settings: Value = serde_json::from_slice(&fs::read(&path)?)?;
    settings["context"]["activity_limit"] = json!(0);
    fs::write(&path, serde_json::to_vec_pretty(&settings)?)?;

    for format in [&[][..], &["--json"], &["--format", "toon"]] {
        for intent in ["handoff", "orient"] {
            let mut first = vec!["context", "--for", intent, "--activity-limit", "1"];
            first.extend_from_slice(format);
            let first = oracle(&driver, activity.path(), &first)?;
            assert_eq!(first.status.code(), Some(0));
            let result: Value = if format == ["--json"] {
                serde_json::from_slice(&first.stdout)?
            } else {
                toon_format::decode_default(std::str::from_utf8(&first.stdout)?)?
            };
            let cursor = result["next_cursor"]
                .as_str()
                .ok_or("missing intent cursor")?;
            let mut args = vec![
                "context",
                "--for",
                intent,
                "--activity-limit",
                "100",
                "--after",
                cursor,
            ];
            args.extend_from_slice(format);
            let expected = oracle(&driver, activity.path(), &args)?;
            let omitted = intent == "handoff" || format == ["--json"];
            assert_eq!(expected.status.code(), Some(if omitted { 2 } else { 0 }));
            compare(&expected, &native(activity.path(), &args)?, &args);
        }

        let mut args = vec!["context", "--for", "handoff", "--token-budget", "500"];
        args.extend_from_slice(format);
        let expected = oracle(&driver, basic.path(), &args)?;
        assert_eq!(expected.status.code(), Some(2));
        let diagnostics = std::str::from_utf8(&expected.stderr)?;
        assert_eq!(
            diagnostics
                .matches("[pm] warning: settings_read_invalid_schema")
                .count(),
            1
        );
        compare(&expected, &native(basic.path(), &args)?, &args);
    }
    Ok(())
}

/// Dedicated history corpus using the same fixed-clock oracle as orientation reads.
#[path = "support/history_output_differential.rs"]
mod history_output_differential;

/// List and context retain explicit path spelling and discover from the real cwd.
#[test]
#[cfg(any(unix, windows))]
fn symlinked_root_cursors_match_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("symlinked root cursors") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = scratch.path().join("project");
    fs::create_dir(&root)?;
    assert!(
        oracle(&driver, &root, &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    fixture(
        &root,
        &[
            item("sample-one", "Task", "open", 1),
            item("sample-two", "Task", "open", 2),
        ],
    )?;
    let link = scratch.path().join("alias");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&root, &link)?;
    #[cfg(windows)]
    {
        #[path = "support/windows_fs.rs"]
        #[allow(dead_code)]
        mod windows_fs;
        if !windows_fs::symlink_created(std::os::windows::fs::symlink_dir(&root, &link))? {
            return Ok(());
        }
    }
    let direct = root.join(".agents/pm");
    let explicit = link.join(".agents/pm");
    for surface in ["list", "context"] {
        for (cwd, tracker) in [
            (root.as_path(), Some(direct.as_path())),
            (root.as_path(), Some(explicit.as_path())),
            (link.as_path(), None),
        ] {
            let mut args = Vec::new();
            if let Some(tracker) = tracker {
                args.extend(["--pm-path", tracker.to_str().ok_or("tracker path UTF-8")?]);
            }
            args.extend([surface, "--limit", "1", "--json"]);
            let expected = oracle(&driver, cwd, &args)?;
            assert!(
                expected.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&expected.stderr)
            );
            let packet: Value = serde_json::from_slice(&expected.stdout)?;
            assert!(packet["next_cursor"].is_string(), "{args:?}: {packet}");
            let mut invocation = native_invocation(cwd, &args);
            if surface == "list" {
                invocation.args(["--timestamp", CLOCK]);
            }
            compare(&expected, &invocation.output()?, &args);
        }
    }
    Ok(())
}

/// Every stored record and lock with its bytes, so any write shows.
fn stored_files(tracker: &Path) -> Result<Vec<(PathBuf, Vec<u8>)>, std::io::Error> {
    let mut files = Vec::new();
    for folder in ["tasks", "history", "locks"] {
        for entry in fs::read_dir(tracker.join(folder)).into_iter().flatten() {
            let path = entry?.path();
            files.push((path.clone(), fs::read(path)?));
        }
    }
    files.sort();
    Ok(files)
}

/// An explicit path without a tracker is refused like the published CLI, for reads and
/// writes, although a folder above it holds one.
#[test]
fn explicit_paths_never_select_a_tracker_above_them() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("explicit tracker path") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    fixture(root.path(), &[item("sample-root", "Task", "open", 1)])?;
    fs::create_dir_all(root.path().join("src/deep"))?;
    let tracker = root.path().join(".agents/pm");
    let before = stored_files(&tracker)?;
    let settings = fs::read(tracker.join("settings.json"))?;
    assert!(!before.is_empty());
    let create = [
        "create",
        "--id",
        "sample-new",
        "--title",
        "New",
        "--type",
        "Task",
        "--author",
        "probe",
    ];
    let commands: [&[&str]; 12] = [
        &["--json", "history", "sample-root"],
        &["list"],
        &["list", "--json"],
        &["get", "sample-root"],
        &["context", "--json"],
        &["history", "sample-root", "--json"],
        &["files", "sample-root", "--json"],
        &["claim", "sample-root", "--json"],
        &["close", "sample-root", "done", "--json"],
        &["comment", "sample-root", "hi", "--author", "probe"],
        &["update", "sample-root", "--status", "open"],
        &create,
    ];
    for path in [
        "src",
        "src/deep",
        "absent",
        ".agents",
        ".agents/pm/settings.json",
    ] {
        let selected = root.path().join(path);
        let selected = selected.to_str().ok_or("tracker path")?;
        for command in commands {
            let mut args = vec!["--pm-path", selected];
            args.extend(command);
            let expected = oracle(&driver, root.path(), &args)?;
            assert!(!expected.status.success(), "{args:?}");
            compare(&expected, &native(root.path(), &args)?, &args);
        }
    }
    // The invalid settings of the tracker above cause no warning for the named folder.
    fs::write(tracker.join("settings.json"), r#"{"id_prefix":3}"#)?;
    for command in [&["context", "--json"][..], &["context"], &["list"]] {
        let mut args = vec!["--pm-path", "src"];
        args.extend(command);
        let expected = oracle(&driver, root.path(), &args)?;
        compare(&expected, &native(root.path(), &args)?, &args);
    }
    // Parent components fold before links are followed, so the target stays out of it.
    #[cfg(unix)]
    {
        let elsewhere = root.path().join("elsewhere");
        fs::create_dir_all(elsewhere.join("child"))?;
        fs::create_dir(root.path().join("folder"))?;
        std::os::unix::fs::symlink(elsewhere.join("child"), root.path().join("folder/link"))?;
        let init = ["--pm-path", "elsewhere", "init", "other-", "--defaults"];
        assert!(oracle(&driver, root.path(), &init)?.status.success());
        let args = ["--pm-path", "folder/link/..", "list", "--json"];
        let expected = oracle(&driver, root.path(), &args)?;
        let actual = native(root.path(), &args)?;
        // The published CLI also hints at the other tracker, which pm-rust does not.
        let mut refusals = Vec::new();
        for output in [&expected, &actual] {
            assert_eq!(output.status.code(), Some(3));
            let refusal: Value = serde_json::from_slice(&output.stderr)?;
            refusals.push(["code", "detail", "recovery"].map(|key| refusal[key].clone()));
        }
        assert_eq!(refusals[0], refusals[1]);
    }
    fs::write(tracker.join("settings.json"), settings)?;
    assert_eq!(stored_files(&tracker)?, before);
    // Without a path, the same folder still finds the tracker above it.
    // GH-1902: another tool's settings.json (keys, but neither id_prefix nor
    // item_format) in a folder named by --pm-path makes the folder stand for
    // .agents/pm below it. The refusal names that tracker, never the folder. A
    // folder that holds item history itself stays the tracker.
    foreign_settings_stand_for_the_tracker_below(&driver, root.path())?;
    let deep = root.path().join("src/deep");
    for output in [
        oracle(&driver, &deep, &["list"])?,
        native(&deep, &["list"])?,
    ] {
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("sample-root"));
    }
    Ok(())
}

/// `init` with an explicit path creates the tracker in that folder itself. Reads, writes
/// and project paths there match, although a folder above holds another tracker.
#[test]
fn root_layout_tracker_matches_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("root layout tracker") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let sides = [tempfile::tempdir()?, tempfile::tempdir()?];
    for side in &sides {
        for args in [
            &["init", "outer-", "--defaults"][..],
            &["--pm-path", "tracker", "init", "sample-", "--defaults"],
            // Another tracker below the named one stays out of it, too.
            &[
                "--pm-path",
                "tracker/.agents/pm",
                "init",
                "inner-",
                "--defaults",
            ],
        ] {
            assert!(oracle(&driver, side.path(), args)?.status.success());
        }
        fs::create_dir_all(side.path().join("tracker/src"))?;
        fs::write(side.path().join("tracker/src/in.txt"), "text")?;
        // Both sides start from the same record, because identifiers are otherwise random.
        let created = native(
            side.path(),
            &[
                "--pm-path",
                "tracker",
                "create",
                "--id",
                "sample-one",
                "--title",
                "One",
                "--type",
                "Task",
                "--author",
                "probe",
            ],
        )?;
        assert!(created.status.success());
        // A Git worktree in the project holds a copy of the same item.
        let copy = side
            .path()
            .join("tracker/.worktrees/feature/.agents/pm/tasks");
        fs::create_dir_all(&copy)?;
        fs::copy(
            side.path().join("tracker/tasks/sample-one.toon"),
            copy.join("sample-one.toon"),
        )?;
    }
    let link = "path=src/in.txt,scope=project";
    for command in [
        &["files", "sample-one", "--add", link, "--json"][..],
        &["files", "sample-one", "--json"],
        &["deps", "sample-one", "--json"],
        &["list", "--json"],
        &["claim", "sample-one", "--author", "probe", "--json"],
        &["release", "sample-one", "--author", "probe", "--json"],
        &["close", "sample-one", "done", "--author", "probe", "--json"],
    ] {
        let mut args = vec!["--pm-path", "tracker"];
        args.extend(command);
        let expected = oracle(&driver, sides[0].path(), &args)?;
        assert!(expected.status.success(), "{args:?}");
        let actual = native(sides[1].path(), &args)?;
        let clock = |output: &Output| -> Result<Value, serde_json::Error> {
            let mut value: Value = serde_json::from_slice(&output.stdout)?;
            strip_clock(&mut value);
            Ok(value)
        };
        assert_eq!(clock(&actual)?, clock(&expected)?, "{args:?}");
    }
    for side in &sides {
        let shown = native(side.path(), &["--pm-path", "tracker", "get", "sample-one"])?;
        assert!(shown.status.success());
        for other in [".agents/pm", "tracker/.agents/pm"] {
            let copy = side.path().join(other).join("tasks/sample-one.toon");
            assert!(!copy.exists());
        }
    }
    Ok(())
}

/// GH-1902: an explicit path whose `settings.json` belongs to another tool stands for the
/// `.agents/pm` tracker below it, and the published refusal names that tracker. A folder
/// that keeps item history or a schema itself stays the tracker, like an empty settings
/// document or a folder named `.agents/pm`, and a tracker below is selected.
fn foreign_settings_stand_for_the_tracker_below(driver: &Path, root: &Path) -> TestResult {
    let selected = root.join(".agents/pm");
    let before = stored_files(&selected)?;
    // A process names its folder with links resolved, and temporary folders of macOS lie behind one.
    let shown = if cfg!(windows) {
        root.to_path_buf()
    } else {
        fs::canonicalize(root)?
    };
    // Another tool's settings: object keys, also in a document with comments, or a
    // string value; none of them names id_prefix or item_format.
    for (folder, settings) in [
        ("editor", r#"{"name":"editor","version":"1"}"#),
        (
            "commented",
            "{\n  // editor settings\n  \"name\": \"editor\",\n  \"version\": \"2\"\n}\n",
        ),
        ("string", r#""editor""#),
    ] {
        let folder_root = root.join(folder);
        fs::create_dir_all(&folder_root)?;
        fs::write(folder_root.join("settings.json"), settings)?;
        for command in [&["list", "--json"][..], &FOREIGN_CREATE[..]] {
            let mut args = vec!["--pm-path", folder];
            args.extend(command);
            let expected = oracle(driver, root, &args)?;
            assert_eq!(
                parity_exit::completed(expected.status).code(),
                Some(3),
                "{args:?}"
            );
            // The JSON refusal names the tracker below the folder in its retry; the
            // human refusal of create is compared as it is.
            if command.contains(&"--json") {
                let refusal: Value = serde_json::from_slice(&expected.stderr)?;
                assert_eq!(refusal["code"], "tracker_root_missing", "{args:?}");
                let retry = refusal["recovery"]["suggested_retry_args"]
                    .as_array()
                    .map(|parts| {
                        parts
                            .iter()
                            .map(|part| part.as_str().unwrap_or("").to_owned())
                            .collect::<Vec<_>>()
                    })
                    .ok_or("retry arguments")?;
                assert_eq!(
                    retry,
                    [
                        "--pm-path",
                        shown
                            .join(folder)
                            .join(".agents")
                            .join("pm")
                            .to_str()
                            .ok_or("tracker path")?,
                        "init",
                        "--defaults",
                        "--agent-guidance",
                        "skip"
                    ],
                    "{args:?}"
                );
            }
            compare(&expected, &native(root, &args)?, &args);
        }
    }
    folder_with_tracker_storage_stays_the_tracker(driver, root)?;
    // A tracker below another tool's settings is selected like one in .agents/pm.
    let below = ["--pm-path", "editor", "init", "inner-", "--defaults"];
    assert!(oracle(driver, root, &below)?.status.success());
    for command in [&["list", "--json"][..], &["context", "--json"][..]] {
        let args = ["--pm-path", "editor", command[0], command[1]];
        let expected = oracle(driver, root, &args)?;
        assert!(expected.status.success(), "{args:?}");
        // List output carries the read clock, so the native side reads the fixed clock.
        let mut command = native_invocation(root, &args);
        command.arg("--timestamp").arg(CLOCK);
        compare(&expected, &command.output()?, &args);
    }
    assert_eq!(stored_files(&selected)?, before);
    Ok(())
}

/// The create command both foreign-settings checks run against a selected tracker.
const FOREIGN_CREATE: [&str; 9] = [
    "create",
    "--id",
    "sample-foreign",
    "--title",
    "Foreign",
    "--type",
    "Task",
    "--author",
    "probe",
];

/// A folder that keeps item history or a schema beside another tool's settings stays the
/// tracker, as does a folder with settings that name no key or one named `.agents/pm`.
/// Both sides get their own copy, because create stores the item there.
fn folder_with_tracker_storage_stays_the_tracker(driver: &Path, root: &Path) -> TestResult {
    for (folder, settings, stored) in [
        (
            "history-{}",
            r#"{"name":"editor"}"#,
            Some("history/old.jsonl"),
        ),
        (
            "statuses-{}",
            r#"{"name":"editor"}"#,
            Some("schema/statuses.json"),
        ),
        (
            "workflows-{}",
            r#"{"name":"editor"}"#,
            Some("schema/workflows.json"),
        ),
        ("empty-{}", "{}", None),
        ("nested-{}/.agents/pm", r#"{"name":"editor"}"#, None),
    ] {
        let mut outputs = Vec::new();
        for side in ["oracle", "native"] {
            let folder_root = root.join(folder.replace("{}", side));
            fs::create_dir_all(&folder_root)?;
            fs::write(folder_root.join("settings.json"), settings)?;
            if let Some(stored) = stored {
                let path = folder_root.join(stored);
                fs::create_dir_all(path.parent().ok_or("stored parent")?)?;
                fs::write(path, "{}\n")?;
            }
            let mut side_outputs = Vec::new();
            for command in [&["list", "--json"][..], &FOREIGN_CREATE[..]] {
                let mut args = vec![
                    "--pm-path".to_owned(),
                    folder_root.to_string_lossy().into_owned(),
                ];
                args.extend(command.iter().map(ToString::to_string));
                let borrowed = args.iter().map(String::as_str).collect::<Vec<_>>();
                let output = if side == "oracle" {
                    oracle(driver, root, &borrowed)?
                } else {
                    // List output carries the read clock, so the native side reads the
                    // oracle's fixed clock.
                    let mut command = native_invocation(root, &borrowed);
                    command.arg("--timestamp").arg(CLOCK);
                    command.output()?
                };
                side_outputs.push((args, output));
            }
            outputs.push(side_outputs);
        }
        for ((args, expected), (_, actual)) in outputs[0].iter().zip(&outputs[1]) {
            assert!(expected.status.success(), "{args:?}");
            // The folder stays the tracker although its settings are another tool's,
            // so the published CLI reads an invalid settings schema, warns and uses
            // its defaults (which also prefixes a created id). The native still reads
            // such legacy documents without the settings_read_invalid_schema warning
            // (pm-rust-settings-fallback-parity). Selection and list output match; the
            // known difference is the warning and the default prefix.
            let warning = String::from_utf8_lossy(&expected.stderr);
            let warnings: Vec<&str> = warning
                .lines()
                .filter(|line| line.contains("settings_read_invalid_schema"))
                .collect();
            // The JSON envelope carries one warning line; the human create output adds
            // its warning receipt line.
            assert!((1..=2).contains(&warnings.len()), "{args:?}");
            assert!(
                warning
                    .lines()
                    .all(|line| line.is_empty() || line.contains("settings_read_invalid_schema")),
                "{args:?}"
            );
            assert!(actual.stderr.is_empty(), "{args:?}");
            assert!(actual.status.success(), "{args:?}");
            if args.iter().any(|arg| *arg == "list") {
                let mut expected = expected.clone();
                expected.stderr.clone_from(&actual.stderr);
                compare(
                    &expected,
                    actual,
                    &args.iter().map(String::as_str).collect::<Vec<_>>(),
                );
            } else {
                assert!(
                    String::from_utf8_lossy(&expected.stdout).contains("pm-sample-foreign"),
                    "{args:?}"
                );
                assert!(
                    String::from_utf8_lossy(&actual.stdout).contains("sample-foreign"),
                    "{args:?}"
                );
            }
        }
        assert!(outputs[1][1].1.status.success());
        assert!(
            root.join(folder.replace("{}", "native"))
                .join("tasks/sample-foreign.toon")
                .is_file(),
            "{folder}"
        );
    }
    Ok(())
}

/// Removes write times, which only the published side can fix.
fn strip_clock(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|key, _| {
                !matches!(
                    key.as_str(),
                    "updated_at" | "now" | "revision" | "timestamp"
                )
            });
            fields.values_mut().for_each(strip_clock);
        }
        Value::Array(values) => values.iter_mut().for_each(strip_clock),
        _ => {}
    }
}
