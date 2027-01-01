//! Black-box dispatch acceptance for every CLI subcommand and refusal path.
//!
//! Each case executes the compiled `pm-rust` binary as a real process and
//! asserts exit codes and stderr text, so the full argument-parsing and
//! dispatch surface is exercised exactly as callers experience it.

use std::fs;
use std::process::Command;

use tempfile::TempDir;

#[allow(dead_code)]
#[path = "support/published_cli.rs"]
mod published_cli;

#[cfg(any(target_os = "linux", windows))]
#[path = "support/native_path.rs"]
mod test_native_path;

/// Builds a tracker fixture and returns its workspace directory.
fn workspace() -> Result<TempDir, Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().join(".agents/pm");
    fs::create_dir_all(&root)?;
    fs::write(
        root.join("settings.json"),
        r#"{"id_prefix":"sample-","item_format":"toon","locks":{"ttl_seconds":1800,"wait_ms":1000}}"#,
    )?;
    Ok(directory)
}

/// Explicit lifecycle commands reject missing IDs before creating any locks.
#[test]
fn explicit_lifecycle_commands_require_item_identifiers() -> Result<(), Box<dyn std::error::Error>>
{
    let workspace = workspace()?;
    for command in ["release", "start-task", "pause-task"] {
        let output = pm_rust(&workspace, &[command, "--author", "cli-agent", "--json"])?;
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains("<ID>"));
        assert!(!workspace.path().join(".agents/pm/locks").exists());
    }
    Ok(())
}

/// Ownership dispatch refuses corrupt configuration and missing alias targets.
#[test]
fn ownership_dispatch_preserves_configuration_and_alias_failures()
-> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    let root = workspace.path().join(".agents/pm");
    fs::write(root.join("settings.json"), "invalid")?;
    for command in ["claim", "release", "start-task", "pause-task"] {
        let output = pm_rust(
            &workspace,
            &[command, "sample-missing", "--author", "cli-agent", "--json"],
        )?;
        assert!(!output.status.success());
        assert_eq!(output.stdout, Vec::<u8>::new());
        assert!(String::from_utf8_lossy(&output.stderr).contains("expected value"));
        assert!(!root.join("locks").exists());
        assert_eq!(fs::read_to_string(root.join("settings.json"))?, "invalid");
    }
    fs::write(root.join("settings.json"), "{}")?;
    for command in ["start-task", "pause-task"] {
        expect_err(
            &workspace,
            &[command, "sample-missing", "--author", "cli-agent", "--json"],
            "Item sample-missing not found",
        )?;
    }
    Ok(())
}

/// Runs the binary with arguments inside one fixture workspace.
fn pm_rust(
    workspace: &TempDir,
    arguments: &[&str],
) -> Result<std::process::Output, Box<dyn std::error::Error>> {
    Ok(Command::new(env!("CARGO_BIN_EXE_pm-rust"))
        .current_dir(workspace.path())
        .args(["--workspace=."])
        .args(arguments)
        .output()?)
}

/// Parser refusals identify the rejected short option or extra positional token.
#[test]
fn orientation_refusals_name_the_rejected_argument() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    for (command, positional) in [
        ("context", vec![]),
        ("history", vec!["sample-a"]),
        ("deps", vec!["sample-a"]),
    ] {
        for rejected in ["-v", "extra", "--bogus=value"] {
            for json in [false, true] {
                let mut args = vec![command];
                args.extend(&positional);
                // This allowed option must never be reported as the rejected token.
                args.extend(["--limit", "1"].into_iter().filter(|_| command != "deps"));
                if json {
                    args.push("--json");
                }
                args.push(rejected);
                let output = pm_rust(&workspace, &args)?;
                let stderr = String::from_utf8(output.stderr)?;
                let token = rejected.split('=').next().unwrap_or_default();
                assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
                assert!(output.stdout.is_empty());
                assert!(
                    stderr.contains(&format!("Native {command} does not support {token};")),
                    "{args:?}: {stderr}"
                );
                if json {
                    let payload: serde_json::Value = serde_json::from_str(&stderr)?;
                    assert_eq!(payload["code"], "unsupported_native_option");
                    assert_eq!(payload["flag"], token);
                    assert_eq!(payload["value"], token);
                    assert_eq!(payload["refusal"]["exit_code"], 2);
                }
            }
        }
    }
    assert!(!workspace.path().join(".agents/pm/locks").exists());
    Ok(())
}

/// Invalid history names have identical refusals regardless of an escaped file's existence.
#[test]
fn history_invalid_id_refuses_before_filesystem_lookup() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    let root = workspace.path().join(".agents/pm");
    fs::create_dir_all(root.join("history"))?;
    let outside = workspace.path().join(".agents/outside-x.jsonl");
    for json in [false, true] {
        let mut args = vec!["history", "../../outside-x"];
        if json {
            args.push("--json");
        }
        let missing = pm_rust(&workspace, &args)?;
        fs::write(&outside, "outside bytes must never be read\n")?;
        let existing = pm_rust(&workspace, &args)?;
        assert_eq!(missing.status.code(), Some(2));
        assert_eq!(existing.status.code(), Some(2));
        assert!(missing.stdout.is_empty());
        assert!(existing.stdout.is_empty());
        assert_eq!(missing.stderr, existing.stderr);
        assert!(
            String::from_utf8(missing.stderr)?
                .contains("Invalid history item id: expected a single filename.")
        );
        assert_eq!(fs::read(&outside)?, b"outside bytes must never be read\n");
        fs::remove_file(&outside)?;
    }
    assert!(!root.join("locks").exists());
    Ok(())
}

/// Orientation words in other commands retain the selected command's Clap refusal.
#[test]
fn orientation_values_do_not_reclassify_unrelated_commands()
-> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    for (arguments, control) in [
        (
            vec!["search", "history", "--bogus"],
            vec!["search", "fixture", "--bogus"],
        ),
        (
            vec!["create", "--title", "deps", "--bogus"],
            vec!["create", "--title", "fixture", "--bogus"],
        ),
        (
            vec!["get", "context", "--bogus"],
            vec!["get", "fixture", "--bogus"],
        ),
    ] {
        let expected = pm_rust(&workspace, &control)?;
        let actual = pm_rust(&workspace, &arguments)?;
        assert_eq!(actual.status.code(), Some(2));
        assert!(actual.stdout.is_empty());
        assert_eq!(actual.stderr, expected.stderr, "{arguments:?}");
        assert!(!String::from_utf8_lossy(&actual.stderr).contains("unsupported_native_option"));
    }
    assert!(!workspace.path().join(".agents/pm/locks").exists());
    Ok(())
}

/// Runs the binary expecting success.
fn expect_ok(workspace: &TempDir, arguments: &[&str]) -> Result<(), Box<dyn std::error::Error>> {
    let output = pm_rust(workspace, arguments)?;
    assert!(
        output.status.success(),
        "pm-rust {arguments:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

/// Runs the binary expecting a typed failure with stable stderr text.
fn expect_err(
    workspace: &TempDir,
    arguments: &[&str],
    needle: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let output = pm_rust(workspace, arguments)?;
    assert!(
        !output.status.success(),
        "pm-rust {arguments:?} unexpectedly succeeded"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(needle),
        "pm-rust stderr missing {needle:?}: {stderr}"
    );
    Ok(())
}

/// Seeds one canonical item into the fixture workspace.
fn seed_item(workspace: &TempDir) -> Result<(), Box<dyn std::error::Error>> {
    expect_ok(
        workspace,
        &[
            "create",
            "--id=sample-cli",
            "--title=Dispatch target",
            "--type=Task",
            "--author=cli-agent",
        ],
    )
}

/// Delivery failures retain successful mutations and report failures from read projections.
#[test]
fn round5_read_and_mutation_delivery_failures_retain_commits()
-> Result<(), Box<dyn std::error::Error>> {
    use std::process::Stdio;
    let workspace = workspace()?;
    for args in [
        vec![
            "create",
            "--id",
            "sample-delivery",
            "--title",
            "Delivery",
            "--type",
            "Task",
            "--author",
            "cli-agent",
        ],
        vec![
            "update",
            "sample-delivery",
            "--title",
            "Retained",
            "--author",
            "cli-agent",
        ],
        vec![
            "comment",
            "sample-delivery",
            "Retained comment",
            "--author",
            "cli-agent",
        ],
        vec![
            "close",
            "sample-delivery",
            "Retained close",
            "--validate-close",
            "off",
            "--author",
            "cli-agent",
            "--json",
        ],
        vec!["files", "sample-delivery", "--json"],
        vec!["docs", "sample-delivery", "--json"],
        vec!["context", "--json", "--no-extension-health"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
            .current_dir(workspace.path())
            .args(&args)
            .stdout(Stdio::from(closed_stdout()?))
            .output()?;
        assert!(!output.status.success(), "{args:?}");
        assert!(!output.stderr.is_empty(), "{args:?}");
    }
    let item = pm_rust(&workspace, &["get", "sample-delivery"])?;
    let item: serde_json::Value = serde_json::from_slice(&item.stdout)?;
    assert_eq!(item["title"], "Retained");
    assert_eq!(item["status"], "closed");
    assert!(
        item["comments"]
            .as_array()
            .ok_or("comments")?
            .iter()
            .any(|row| row["text"] == "Retained comment")
    );
    for args in [
        vec!["list", "--timestamp", "invalid"],
        vec!["assurance", "show", "measurement", "missing", "--json"],
    ] {
        let output = pm_rust(&workspace, &args)?;
        assert!(!output.status.success(), "{args:?}");
        assert!(output.stdout.is_empty());
    }
    Ok(())
}

/// Verified history succeeds strictly and propagates a reader closing its output pipe.
#[test]
fn history_strict_success_and_closed_pipe() -> Result<(), Box<dyn std::error::Error>> {
    use std::process::Stdio;
    let workspace = workspace()?;
    seed_item(&workspace)?;
    for (flags, message) in [
        (
            vec!["history", "sample-cli", "--full", "--compact"],
            "mutually exclusive",
        ),
        (
            vec!["history", "sample-cli", "--strict-exit"],
            "requires --verify",
        ),
    ] {
        expect_err(&workspace, &flags, message)?;
    }
    expect_ok(
        &workspace,
        &[
            "history",
            "sample-cli",
            "--verify",
            "--strict-exit",
            "--json",
        ],
    )?;
    let path = workspace.path().join(".agents/pm/history/sample-cli.jsonl");
    let mut entry: serde_json::Value = serde_json::from_str(fs::read_to_string(&path)?.trim())?;
    entry["author"] = serde_json::json!("fixture".repeat(100_000));
    fs::write(&path, format!("{}\n", serde_json::to_string(&entry)?))?;
    let before = fs::read(&path)?;
    let refused = pm_rust(
        &workspace,
        &[
            "history",
            "sample-cli",
            "--verify",
            "--strict-exit",
            "--json",
        ],
    )?;
    assert!(!refused.status.success());
    let verified: serde_json::Value = serde_json::from_slice(&refused.stdout)?;
    assert_eq!(verified["verification"]["ok"], false);
    // Confirm the edited stream loads before isolating the closed-pipe failure.
    expect_ok(&workspace, &["history", "sample-cli", "--full", "--json"])?;
    let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
        .current_dir(workspace.path())
        .args(["--workspace=.", "history", "sample-cli", "--full", "--json"])
        .stdout(Stdio::from(closed_stdout()?))
        .output()?;
    assert_eq!(output.status.code(), Some(2));
    assert!(!output.stderr.is_empty());
    assert_eq!(fs::read(path)?, before);
    Ok(())
}

#[test]
/// Covers the read commands over stored items and their failure paths.
fn list_and_get_dispatch_over_real_processes() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    let output = pm_rust(&workspace, &["list"])?;
    assert!(output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("count: 0"),
        "empty list projection missing"
    );
    seed_item(&workspace)?;
    for format in ["json", "toon"] {
        let output = pm_rust(
            &workspace,
            &["deps", "sample-cli", "--output-format", format],
        )?;
        assert!(output.status.success());
        let value: serde_json::Value = if format == "json" {
            serde_json::from_slice(&output.stdout)?
        } else {
            pm_rust::parse_toon(std::str::from_utf8(&output.stdout)?)?
        };
        assert!(value.is_object());
    }
    let changes = pm_rust(&workspace, &["changes"])?;
    assert!(changes.status.success());
    let page: serde_json::Value = pm_rust::parse_toon(std::str::from_utf8(&changes.stdout)?)?;
    assert!(page["events"].is_array());
    let cancelled = workspace.path().join("cancelled");
    fs::write(&cancelled, b"cancel")?;
    let output = pm_rust(
        &workspace,
        &[
            "changes",
            "--cancel-file",
            cancelled.to_str().ok_or("UTF8")?,
        ],
    )?;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let output = pm_rust(&workspace, &["list", "--status", "open", "--type", "task"])?;
    assert!(String::from_utf8_lossy(&output.stdout).contains("sample-cli"));
    let output = pm_rust(&workspace, &["get", "sample-cli"])?;
    assert!(String::from_utf8_lossy(&output.stdout).contains("Dispatch target"));
    let unknown = pm_rust(&workspace, &["list", "--native-boundary-probe"])?;
    assert_eq!(unknown.status.code(), Some(2));
    assert!(unknown.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&unknown.stderr)
            .contains("unexpected argument '--native-boundary-probe'")
    );
    for args in [
        &["--help"][..],
        &["--version"][..],
        &["context", "--help"][..],
    ] {
        let output = pm_rust(&workspace, args)?;
        assert!(output.status.success());
        assert!(!output.stdout.is_empty());
        assert!(output.stderr.is_empty());
    }
    expect_err(
        &workspace,
        &["get", "sample-missing"],
        "Item sample-missing not found",
    )?;
    Ok(())
}

#[test]
/// Covers create dispatch including its duplicate-id refusal.
fn create_dispatch_succeeds_then_refuses_duplicates() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    seed_item(&workspace)?;
    expect_err(
        &workspace,
        &[
            "create",
            "--id=sample-cli",
            "--title=Duplicate",
            "--type=Task",
            "--author=cli-agent",
        ],
        "already exists",
    )?;
    Ok(())
}

#[test]
/// Covers update dispatch across field kinds, tag CSV handling, and refusals.
#[allow(clippy::too_many_lines)]
fn update_dispatch_covers_fields_and_refusals() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    seed_item(&workspace)?;
    expect_ok(
        &workspace,
        &[
            "update",
            "sample-cli",
            "--title=Renamed by CLI",
            "--description=New description",
            "--status=in_progress",
            "--priority=1",
            "--tags=z,a,a",
            "--body=New body",
            "--author=cli-agent",
            "--message=bulk field update",
        ],
    )?;
    let item = fs::read_to_string(workspace.path().join(".agents/pm/tasks/sample-cli.toon"))?;
    assert!(item.contains("title: Renamed by CLI"));
    assert!(item.contains("description: New description"));
    assert!(item.contains("status: in_progress"));
    assert!(item.contains("priority: 1"));
    // Tags arrive through the CSV value and are canonicalized before storage.
    assert!(item.contains("tags[2]: a,z"));
    assert!(item.contains("body: New body"));
    let history = fs::read_to_string(workspace.path().join(".agents/pm/history/sample-cli.jsonl"))?;
    assert!(history.contains(r#""message":"bulk field update""#));

    expect_err(
        &workspace,
        &["update", "sample-cli", "--author=cli-agent"],
        "at least one field",
    )?;
    expect_err(
        &workspace,
        &["update", "sample-cli", "--title=  ", "--author=cli-agent"],
        "must not be empty",
    )?;
    expect_err(
        &workspace,
        &[
            "update",
            "sample-missing",
            "--title=X",
            "--author=cli-agent",
        ],
        "not found",
    )?;
    Ok(())
}

#[test]
/// Proves the CLI trims whitespace from each `--tags` CSV segment before storing
/// it, so `--tags "alpha, beta"` stores `alpha,beta` rather than ` beta`.
fn update_dispatch_trims_tag_csv_segments() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    seed_item(&workspace)?;
    expect_ok(
        &workspace,
        &[
            "update",
            "sample-cli",
            "--tags=alpha, beta",
            "--author=cli-agent",
        ],
    )?;
    let item = fs::read_to_string(workspace.path().join(".agents/pm/tasks/sample-cli.toon"))?;
    assert!(
        item.contains("tags[2]: alpha,beta"),
        "trailing/leading whitespace was not trimmed from a tag CSV segment: {item}"
    );
    Ok(())
}

#[test]
/// Proves the CLI splits a `--tags` value at semicolons as well as commas, as the
/// published CLI does since GH-1882, so `--tags "alpha; beta"` stores `alpha,beta`
/// on create and on update, and empty segments store nothing.
fn tag_csv_splits_at_semicolons_on_create_and_update() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    seed_item(&workspace)?;
    expect_ok(
        &workspace,
        &[
            "update",
            "sample-cli",
            "--tags=alpha; beta;;",
            "--author=cli-agent",
        ],
    )?;
    let item = fs::read_to_string(workspace.path().join(".agents/pm/tasks/sample-cli.toon"))?;
    assert!(
        item.contains("tags[2]: alpha,beta"),
        "update kept a semicolon inside a tag: {item}"
    );
    expect_ok(
        &workspace,
        &[
            "create",
            "--id=sample-semi",
            "--title=Semicolon tags",
            "--type=Task",
            "--tags=delta,epsilon;zeta",
            "--author=cli-agent",
        ],
    )?;
    let item = fs::read_to_string(workspace.path().join(".agents/pm/tasks/sample-semi.toon"))?;
    assert!(
        item.contains("tags[3]: delta,epsilon,zeta"),
        "create kept a semicolon inside a tag: {item}"
    );
    Ok(())
}

#[test]
/// Covers comment dispatch including its empty-text refusal.
fn comment_dispatch_appends_and_refuses_empty_text() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    seed_item(&workspace)?;
    expect_ok(
        &workspace,
        &[
            "comment",
            "sample-cli",
            "note from dispatch test",
            "--author=cli-agent",
        ],
    )?;
    let item = fs::read_to_string(workspace.path().join(".agents/pm/tasks/sample-cli.toon"))?;
    assert!(item.contains("note from dispatch test"));
    expect_err(
        &workspace,
        &["comment", "sample-cli", "   ", "--author=cli-agent"],
        "must not be empty",
    )?;
    expect_err(
        &workspace,
        &["comment", "sample-missing", "text", "--author=cli-agent"],
        "not found",
    )?;
    Ok(())
}

#[test]
/// Covers close dispatch including its terminal-item refusal.
fn close_dispatch_closes_once_and_refuses_repeats() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    seed_item(&workspace)?;
    expect_ok(
        &workspace,
        &[
            "close",
            "sample-cli",
            "--reason=dispatch complete",
            "--author=cli-agent",
        ],
    )?;
    let item = fs::read_to_string(workspace.path().join(".agents/pm/tasks/sample-cli.toon"))?;
    assert!(item.contains("status: closed"));
    assert!(item.contains("close_reason: dispatch complete"));
    expect_err(
        &workspace,
        &[
            "close",
            "sample-cli",
            "--reason=again",
            "--author=cli-agent",
        ],
        "already terminal",
    )?;
    expect_err(
        &workspace,
        &["close", "sample-cli", "--reason=  ", "--author=cli-agent"],
        "Close reason text",
    )?;
    Ok(())
}

/// A contender between the two CLI steps leaves close durable and suppresses close replay.
#[cfg(target_os = "linux")]
#[test]
#[allow(
    clippy::too_many_lines,
    reason = "the interposed release and its durable close assertions share one fixture"
)]
fn close_release_contention_reports_only_release_recovery() -> Result<(), Box<dyn std::error::Error>>
{
    let caller = workspace()?;
    let selected = workspace()?;
    seed_item(&caller)?;
    seed_item(&selected)?;
    let root = selected.path().join(".agents/pm");
    let scope = root.to_str().ok_or("selected tracker path")?;
    let item = root.join("tasks/sample-cli.toon");
    let history = root.join("history/sample-cli.jsonl");
    let mut command = Command::new(env!("CARGO_BIN_EXE_pm-rust"));
    command
        .current_dir(caller.path())
        .env("PM_LOCK_WAIT_MS", "0")
        .args([
            "--pm-path",
            scope,
            "close",
            "sample-cli",
            "Done",
            "--author=cli-agent",
            "--release-assignment",
            "--json",
        ]);
    let output = interpose_close_release(&mut command, &root, false)?;
    assert_eq!(
        output.status.code(),
        Some(4),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty());
    let receipt: serde_json::Value = serde_json::from_slice(&output.stderr)?;
    assert_eq!(receipt["code"], "lock_conflict");
    assert_eq!(
        receipt["examples"],
        serde_json::json!(["pm release --help"])
    );
    assert!(
        receipt["recovery"]["attempted_command"]
            .as_str()
            .ok_or("attempted command")?
            .contains(scope)
    );
    assert!(receipt["why"].to_string().contains("close completed"));
    assert!(
        receipt["required"]
            .to_string()
            .contains("retry the release step")
    );
    assert!(
        receipt["recovery"]["attempted_command"]
            .to_string()
            .contains("--release-assignment")
    );
    for field in ["suggested_retry", "suggested_retry_args"] {
        assert!(receipt["recovery"].get(field).is_none());
    }
    assert!(fs::read_to_string(item)?.contains("status: closed"));
    let history = fs::read_to_string(history)?;
    let last: serde_json::Value = serde_json::from_str(history.lines().last().ok_or("history")?)?;
    assert_eq!(last["op"], "close");
    assert!(
        fs::read_to_string(caller.path().join(".agents/pm/tasks/sample-cli.toon"))?
            .contains("status: open")
    );
    let steps = receipt["next_steps"]
        .as_array()
        .ok_or("close recovery steps")?;
    for name in ["get", "history"] {
        let args = ["pm", "--pm-path", scope, name, "sample-cli"];
        let inspection = steps
            .iter()
            .filter_map(serde_json::Value::as_str)
            .filter_map(pm_rust::parse_command_args)
            .find(|step| step == &args)
            .ok_or("scoped inspection command")?;
        let mut command = Command::new(env!("CARGO_BIN_EXE_pm-rust"));
        command.current_dir(caller.path()).args(&inspection[1..]);
        if name == "history" {
            command.arg("--json");
        }
        let inspected = command.output()?;
        assert!(inspected.status.success(), "{inspected:?}");
        let inspected: serde_json::Value = serde_json::from_slice(&inspected.stdout)?;
        if name == "get" {
            assert_eq!(inspected["status"], "closed");
        } else {
            assert_eq!(inspected["compact_history"][0]["op"], "close");
        }
    }
    Ok(())
}

/// Pauses close at recovery, then interposes a lock after close commits.
#[cfg(target_os = "linux")]
fn interpose_close_release(
    command: &mut Command,
    root: &std::path::Path,
    stale: bool,
) -> Result<std::process::Output, Box<dyn std::error::Error>> {
    use rustix::fs::Mode;
    use std::{io::Write as _, process::Stdio};
    let item = root.join("tasks/sample-cli.toon");
    let history = root.join("history/sample-cli.jsonl");
    let resumed = serde_json::json!({
        "version":1, "id":"sample-cli", "item_type":"Task",
        "item_bytes":fs::read_to_string(&item)?, "history_bytes":fs::read_to_string(&history)?,
    });
    // Close reads this already-committed create journal under the item lock.
    let journal = root.join("runtime/transactions/create-sample-cli.json");
    rustix::fs::mkfifoat(rustix::fs::CWD, &journal, Mode::RUSR | Mode::WUSR)?;
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let interposed = (|| -> Result<Option<fs::File>, Box<dyn std::error::Error>> {
        let mut journal_writer = wait_for_fifo_reader(&mut child, &journal)?;
        // Pause release when its resolved identity reads session attribution,
        // after close has published and dropped its gate.
        let session = root.join("runtime/session.json");
        rustix::fs::mkfifoat(rustix::fs::CWD, &session, Mode::RUSR | Mode::WUSR)?;
        journal_writer.write_all(resumed.to_string().as_bytes())?;
        drop(journal_writer);
        let mut attribution = wait_for_fifo_reader(&mut child, &session)?;
        if !fs::read_to_string(&item)?.contains("status: closed") {
            return Err("release reached session attribution before close committed".into());
        }
        let gate = if stale {
            fs::write(
                root.join("locks/sample-cli.lock"),
                r#"{"created_at":"2000-01-01T00:00:00Z","ttl_seconds":1,"id":"sample-cli","pid":0,"owner":"fixture"}"#,
            )?;
            None
        } else {
            let gate = fs::File::options()
                .read(true)
                .write(true)
                .open(root.join("locks/sample-cli.lock.gate-lease"))?;
            gate.try_lock()?;
            Some(gate)
        };
        attribution.write_all(b"{}")?;
        Ok(gate)
    })();
    if interposed.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let _gate = interposed?;
    wait_for_child_output(child, "close with contended release")
}

/// Bounded writer acquisition for a known child filesystem read.
#[cfg(target_os = "linux")]
fn wait_for_fifo_reader(
    child: &mut std::process::Child,
    path: &std::path::Path,
) -> Result<fs::File, Box<dyn std::error::Error>> {
    use rustix::fs::{Mode, OFlags, open};
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match open(
            path,
            OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(writer) => return Ok(fs::File::from(writer)),
            Err(rustix::io::Errno::NXIO) => {}
            Err(error) => return Err(error.into()),
        }
        if child.try_wait()?.is_some() || Instant::now() >= deadline {
            return Err("child did not reach the expected fixture read".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Drains both pipes even while the command is waiting for its exit status.
#[cfg(target_os = "linux")]
fn wait_for_child_output(
    mut child: std::process::Child,
    operation: &str,
) -> Result<std::process::Output, Box<dyn std::error::Error>> {
    use std::{
        io::Read,
        time::{Duration, Instant},
    };

    fn drain(mut pipe: impl Read) -> std::io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes)?;
        Ok(bytes)
    }
    let output = child.stdout.take().ok_or("missing stdout pipe")?;
    let errors = child.stderr.take().ok_or("missing stderr pipe")?;
    std::thread::scope(|scope| {
        let stdout = scope.spawn(move || drain(output));
        let stderr = scope.spawn(move || drain(errors));
        let deadline = Instant::now() + Duration::from_secs(15);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                result => {
                    let _ = child.kill();
                    child.wait()?;
                    result?;
                    return Err(format!("{operation} did not exit before the deadline").into());
                }
            }
        };
        Ok(std::process::Output {
            status,
            stdout: stdout.join().map_err(|_| "stdout reader panicked")??,
            stderr: stderr.join().map_err(|_| "stderr reader panicked")??,
        })
    })
}

/// Output from both pipes can exceed the capacity of a Linux pipe.
#[cfg(target_os = "linux")]
#[test]
fn contention_fixture_drains_both_child_pipes() -> Result<(), Box<dyn std::error::Error>> {
    use std::process::Stdio;

    let child = Command::new("sh")
        .args([
            "-c",
            "head -c 1048576 /dev/zero && head -c 1048576 /dev/zero >&2",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let output = wait_for_child_output(child, "large output fixture")?;
    assert!(output.status.success());
    assert_eq!(output.stdout.len(), 1_048_576);
    assert_eq!(output.stderr.len(), 1_048_576);
    Ok(())
}

/// Checks that inspecting a committed step selects the same explicit tracker.
#[cfg(target_os = "linux")]
fn assert_partial_inspection_scope(
    receipt: &serde_json::Value,
    scope: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let steps = receipt["next_steps"]
        .as_array()
        .ok_or("partial recovery steps")?;
    for (step, action) in steps.iter().zip(["get", "history"]) {
        let arguments = step
            .as_str()
            .and_then(pm_rust::parse_command_args)
            .ok_or("partial inspection command")?;
        assert_eq!(arguments, ["pm", "--pm-path", scope, action, "sample-cli"]);
    }
    assert_eq!(
        steps[2],
        "Inspect the persisted state before retrying the failed step."
    );
    Ok(())
}

/// A real forced pause reports its saved update when release hits a held lease gate.
#[cfg(target_os = "linux")]
#[test]
fn pause_release_contention_reports_only_release_recovery() -> Result<(), Box<dyn std::error::Error>>
{
    let caller = workspace()?;
    let tracker = workspace()?;
    seed_item(&tracker)?;
    expect_ok(
        &tracker,
        &["claim", "sample-cli", "--start", "--author=cli-agent"],
    )?;
    let root = tracker.path().join(".agents/pm");
    let scope = root.to_str().ok_or("selected tracker path")?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_pm-rust"));
    command
        .current_dir(caller.path())
        .env("PM_LOCK_WAIT_MS", "0")
        .args([
            "--pm-path",
            scope,
            "release",
            "sample-cli",
            "--pause",
            "--force",
            "--author=cli-agent",
            "--json",
        ]);
    let output = interpose_pause_release(&mut command, &root)?;
    assert_eq!(
        output.status.code(),
        Some(4),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt: serde_json::Value = serde_json::from_slice(&output.stderr)?;
    assert_eq!(receipt["code"], "lock_conflict");
    assert_eq!(receipt["recovery"]["completed_step"], "update");
    assert_partial_inspection_scope(&receipt, scope)?;
    assert_eq!(receipt["recovery"]["retry_after_ms"], 250);
    assert!(receipt["recovery"].get("suggested_retry_args").is_none());
    assert!(
        receipt["required"]
            .as_str()
            .is_some_and(|text| text.contains("verify current ownership"))
    );
    let stored = fs::read_to_string(root.join("tasks/sample-cli.toon"))?;
    assert!(stored.contains("status: open") && stored.contains("assignee: cli-agent"));
    Ok(())
}

/// Holds the gate after a pause update commits and before its release.
#[cfg(target_os = "linux")]
fn interpose_pause_release(
    command: &mut Command,
    root: &std::path::Path,
) -> Result<std::process::Output, Box<dyn std::error::Error>> {
    use rustix::fs::{CWD, Mode, mkfifoat};
    use std::{io::Write as _, process::Stdio};
    let first = root.join("runtime/session.json");
    let second = root.join("runtime/release-session.json");
    fs::remove_file(&first)?;
    for path in [&first, &second] {
        mkfifoat(CWD, path, Mode::RUSR | Mode::WUSR)?;
    }
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let interposed = (|| -> Result<fs::File, Box<dyn std::error::Error>> {
        let mut before_update = wait_for_fifo_reader(&mut child, &first)?;
        fs::rename(&second, &first)?;
        before_update.write_all(b"{}")?;
        drop(before_update);
        let mut before_release = wait_for_fifo_reader(&mut child, &first)?;
        let gate = fs::File::options()
            .read(true)
            .write(true)
            .open(root.join("locks/sample-cli.lock.gate-lease"))?;
        gate.try_lock()?;
        before_release.write_all(b"{}")?;
        Ok(gate)
    })();
    if interposed.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let _gate = interposed?;
    wait_for_child_output(child, "pause with contended release")
}

/// Interposes contention after the forced claim commits while the status step prepares.
#[cfg(target_os = "linux")]
#[test]
fn forced_start_contention_reports_only_status_recovery() -> Result<(), Box<dyn std::error::Error>>
{
    let caller = workspace()?;
    let tracker = workspace()?;
    seed_item(&tracker)?;
    expect_ok(
        &tracker,
        &["claim", "sample-cli", "--author=previous-holder"],
    )?;
    let root = tracker.path().join(".agents/pm");
    let scope = root.to_str().ok_or("selected tracker path")?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_pm-rust"));
    command
        .current_dir(caller.path())
        .env("PM_LOCK_WAIT_MS", "0")
        .args([
            "--pm-path",
            scope,
            "start-task",
            "sample-cli",
            "--force",
            "--author=cli-agent",
            "--json",
        ]);
    let output = interpose_claim_status(&mut command, &root)?;
    assert_eq!(
        output.status.code(),
        Some(4),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty());
    let receipt: serde_json::Value = serde_json::from_slice(&output.stderr)?;
    assert_eq!(receipt["code"], "lock_conflict");
    assert_eq!(receipt["recovery"]["completed_step"], "claim");
    assert_partial_inspection_scope(&receipt, scope)?;
    assert!(receipt["recovery"].get("suggested_retry_args").is_none());
    assert!(receipt["recovery"].get("suggested_retry").is_none());
    let stored = fs::read_to_string(root.join("tasks/sample-cli.toon"))?;
    assert!(stored.contains("status: open") && stored.contains("assignee: cli-agent"));
    Ok(())
}

/// Interposes a gate after the forced claim and before its status update.
#[cfg(target_os = "linux")]
fn interpose_claim_status(
    command: &mut Command,
    root: &std::path::Path,
) -> Result<std::process::Output, Box<dyn std::error::Error>> {
    use rustix::fs::{CWD, Mode, mkfifoat};
    use std::{io::Write as _, process::Stdio};
    let first = root.join("runtime/session.json");
    let second = root.join("runtime/start-session.json");
    fs::remove_file(&first)?;
    for path in [&first, &second] {
        mkfifoat(CWD, path, Mode::RUSR | Mode::WUSR)?;
    }
    // Keep derived attribution from replacing the FIFO between the two identity reads.
    let session_gate = fs::File::options()
        .read(true)
        .write(true)
        .open(root.join("locks/session-state.lock.gate-lease"))?;
    session_gate.try_lock()?;
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let interposed = (|| -> Result<fs::File, Box<dyn std::error::Error>> {
        let mut before_claim = wait_for_fifo_reader(&mut child, &first)?;
        fs::rename(&second, &first)?;
        before_claim.write_all(b"{}")?;
        drop(before_claim);
        let mut before_status = wait_for_fifo_reader(&mut child, &first)?;
        let gate = fs::File::options()
            .read(true)
            .write(true)
            .open(root.join("locks/sample-cli.lock.gate-lease"))?;
        gate.try_lock()?;
        before_status.write_all(b"{}")?;
        Ok(gate)
    })();
    if interposed.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let _item_gate = interposed?;
    wait_for_child_output(child, "start with contended status update")
}

/// A future release timestamp refuses before close changes the item or its history.
#[test]
fn close_release_refuses_future_timestamp_before_writing() -> Result<(), Box<dyn std::error::Error>>
{
    let workspace = workspace()?;
    seed_item(&workspace)?;
    expect_ok(&workspace, &["claim", "sample-cli", "--author=cli-agent"])?;
    let root = workspace.path().join(".agents/pm");
    let snapshot = || -> std::io::Result<_> {
        Ok((
            fs::read(root.join("tasks/sample-cli.toon"))?,
            fs::read(root.join("history/sample-cli.jsonl"))?,
        ))
    };
    let before = snapshot()?;
    for (timestamp, expected) in [
        (
            "2099-01-01T00:00:00Z",
            "timestamp must not be in the future",
        ),
        (
            "malformedZ",
            "timestamp must be a non-empty UTC RFC 3339 value",
        ),
        (
            "malformed",
            "timestamp must be a non-empty UTC RFC 3339 value",
        ),
    ] {
        let output = pm_rust(
            &workspace,
            &[
                "close",
                "sample-cli",
                "Verified",
                "--author=cli-agent",
                "--release-assignment",
                "--timestamp",
                timestamp,
                "--json",
            ],
        )?;
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains(expected));
        assert_eq!(snapshot()?, before);
    }
    Ok(())
}

/// A non-UTF-8 workspace argument must not panic a cursor refusal.
/// Linux permits these directory names; macOS rejects them before dispatch.
/// The argument-publisher unit test exercises invalid bytes on every Unix OS.
#[cfg(target_os = "linux")]
#[test]
fn non_utf8_workspace_argument_refuses_a_bad_cursor_without_panic()
-> Result<(), Box<dyn std::error::Error>> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let parent = tempfile::tempdir()?;
    let mut name = OsString::from("ws-");
    name.push(OsString::from_vec(vec![0xff, 0xfe]));
    let workspace = parent.path().join(name);
    let root = workspace.join(".agents/pm");
    fs::create_dir_all(&root)?;
    fs::write(
        root.join("settings.json"),
        r#"{"id_prefix":"sample-","item_format":"toon"}"#,
    )?;
    let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
        .arg("--workspace")
        .arg(&workspace)
        .args(["list", "--json", "--after", "not-a-cursor"])
        .output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(!stderr.contains("panicked"), "{stderr}");
    let payload: serde_json::Value = serde_json::from_str(stderr.trim())?;
    assert_eq!(payload["code"], "invalid_query_cursor");
    assert_eq!(payload["exit_code"], 2);
    assert_eq!(payload["refusal"]["exit_code"], 2);
    assert!(payload["recovery"].get("attempted_command").is_none());
    assert!(payload["recovery"].get("normalized_args").is_none());
    assert_eq!(
        payload["next_steps"][1],
        "Repeat the original query without --after to obtain a fresh cursor."
    );
    assert!(payload["next_steps"][0].as_str().is_some_and(|step| {
        step.contains("tracker path needed by this recovery cannot be encoded as UTF-8")
    }));
    Ok(())
}

#[test]
/// Covers parser-level refusals: unknown commands, missing args, bad workspaces.
fn parser_refusals_exit_with_diagnostics() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
        .current_dir(workspace.path())
        .args(["frobnicate"])
        .output()?;
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unrecognized subcommand") || stderr.contains("Usage"),
        "unknown-command diagnostics missing: {stderr}"
    );

    let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
        .current_dir(workspace.path())
        .arg("create")
        .output()?;
    assert!(!output.status.success());

    let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
        .args(["--workspace=/tmp/definitely-not-a-pm-tracker-42", "list"])
        .output()?;
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.starts_with("Error: Tracker is not initialized\nRun: pm --pm-path "),
        "tracker-not-found diagnostic missing: {stderr}"
    );

    // A path that no command line can repeat gets no retry command.
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
            .arg("--workspace")
            .arg(std::ffi::OsStr::from_bytes(b"/absent-\xff"))
            .arg("list")
            .output()?;
        assert_eq!(output.status.code(), Some(3));
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            "Error: Tracker is not initialized\nUse --json for full recovery details.\n"
        );
    }

    // A tracked workspace whose requested item is absent fails with
    // item-not-found. The no-tracker case is covered by the absolute
    // `--workspace` invocation above.
    expect_err(
        &workspace,
        &["get", "sample-missing"],
        "Item sample-missing not found",
    )?;
    for controls in [
        vec!["--status", "open,closed"],
        vec!["--type", "Task,Issue"],
        vec!["--sort", "invalid"],
        vec!["--order", "desc"],
        vec!["--sort", "title", "--order", "sideways"],
        vec!["--output-limit", "bad"],
        vec!["--output-budget", "bad"],
    ] {
        for json in [false, true] {
            let mut args = vec!["list"];
            if json {
                args.push("--json");
            }
            args.extend(&controls);
            expect_err(&workspace, &args, "invalid read request")?;
        }
    }
    Ok(())
}

/// Each command family refuses invalid preflight input without changing canonical item/history bytes.
#[test]
fn structured_preflight_refusals_preserve_stored_state() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    expect_ok(
        &workspace,
        &[
            "create",
            "--id",
            "sample-preflight",
            "--title",
            "Preflight",
            "--type",
            "Task",
            "--author",
            "cli-agent",
        ],
    )?;
    let root = workspace.path().join(".agents/pm");
    let item = root.join("tasks/sample-preflight.toon");
    let history = root.join("history/sample-preflight.jsonl");
    let before = (fs::read(&item)?, fs::read(&history)?);
    for (args, code) in preflight_refusal_cases() {
        let output = pm_rust(&workspace, &args)?;
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stdout.is_empty());
        let payload: serde_json::Value =
            serde_json::from_slice(&output.stderr).map_err(|error| {
                format!(
                    "{args:?}: {error}: {}",
                    String::from_utf8_lossy(&output.stderr)
                )
            })?;
        assert_eq!(payload["code"], code, "{args:?}: {payload}");
        assert_eq!(payload["exit_code"], 2);
        assert_eq!((fs::read(&item)?, fs::read(&history)?), before);
    }
    let human = pm_rust(&workspace, &["context", "--limit", "bad"])?;
    assert_eq!(human.status.code(), Some(2));
    assert!(human.stdout.is_empty());
    assert!(String::from_utf8_lossy(&human.stderr).contains("Error:"));
    assert_eq!((fs::read(&item)?, fs::read(&history)?), before);
    Ok(())
}

/// Lists invalid input contracts shared by native unit and process coverage.
fn preflight_refusal_cases() -> [(Vec<&'static str>, &'static str); 7] {
    [
        (
            vec!["context", "--limit", "bad", "--json"],
            "invalid_argument_value",
        ),
        (
            vec!["search", "Preflight", "--limit", "bad", "--json"],
            "invalid_argument_value",
        ),
        (
            vec![
                "test",
                "sample-preflight",
                "--remove-index",
                "bad",
                "--json",
            ],
            "invalid_argument_value",
        ),
        (
            vec![
                "close",
                "sample-preflight",
                "--resolution",
                "Fixed",
                "--expected-result",
                "Expected",
                "--actual-result",
                "Observed",
                "--completed-at",
                "bad",
                "--author",
                "cli-agent",
                "--json",
            ],
            "invalid_argument_value",
        ),
        (
            vec![
                "claim",
                "sample-preflight",
                "--start",
                "--next",
                "--author",
                "cli-agent",
                "--json",
            ],
            "invalid_argument_value",
        ),
        (
            vec![
                "item",
                "deps",
                "sample-preflight",
                "--format",
                "context",
                "--cursor",
                "broken",
                "--json",
            ],
            "invalid_query_cursor",
        ),
        (
            vec![
                "deps",
                "sample-preflight",
                "--format",
                "context",
                "--token-budget",
                "1",
                "--json",
            ],
            "invalid_argument_value",
        ),
    ]
}

/// Startup normalization accepts scope aliases and refuses incomplete or unsupported namespaces.
#[test]
fn startup_argument_boundaries_are_read_only() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    let settings = workspace.path().join(".agents/pm/settings.json");
    let before = fs::read(&settings)?;
    for (args, exit) in [
        (vec![], 2),
        (vec!["item"], 2),
        // Canonical collection commands reach the tracker and report the absent item.
        (vec!["item", "files", "sample-missing"], 3),
        (vec!["assurance", "show", "measurement"], 2),
    ] {
        let output = pm_rust(&workspace, &args)?;
        assert_eq!(output.status.code(), Some(exit), "{args:?}");
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
        assert_eq!(fs::read(&settings)?, before);
    }
    for scope in [
        vec!["--workspace", "."],
        vec!["--pm-path", "."],
        vec!["--path", "."],
        vec!["--workspace=."],
        vec!["--pm-path=."],
        vec!["--path=."],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
            .current_dir(workspace.path())
            .args(&scope)
            .args(["context", "--json", "--no-extension-health"])
            .output()?;
        assert!(
            output.status.success(),
            "{scope:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(serde_json::from_slice::<serde_json::Value>(&output.stdout)?.is_object());
        assert_eq!(fs::read(&settings)?, before);
    }
    Ok(())
}

/// Workspace aliases and canonical dependency commands preserve structured parser refusals.
#[test]
fn scoped_alias_refusals_match_the_native_command() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    for flag in ["--workspace", "--pm-path", "--path"] {
        for prefix in [
            vec![flag.to_owned(), ".".to_owned()],
            vec![format!("{flag}=.")],
        ] {
            for command in [
                vec!["context"],
                vec!["deps", "sample-a"],
                vec!["item", "deps", "sample-a"],
            ] {
                let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
                    .current_dir(workspace.path())
                    .args(&prefix)
                    .args(&command)
                    .args(["--bogus=value", "--json"])
                    .output()?;
                assert_eq!(output.status.code(), Some(2));
                let payload: serde_json::Value = serde_json::from_slice(&output.stderr)?;
                assert_eq!(payload["code"], "unsupported_native_option");
                assert_eq!(payload["flag"], "--bogus");
                assert_eq!(payload["recovery"]["normalized_args"][0], "--pm-path");
                assert_eq!(payload["recovery"]["normalized_args"][1], ".");
                assert_eq!(
                    payload["recovery"]["normalized_args"][2],
                    if command == ["context"] {
                        "context"
                    } else {
                        "item"
                    }
                );
            }
        }
    }
    Ok(())
}

/// Parser failures use the same credential projection as structured command refusals.
#[test]
fn parser_diagnostics_redact_credential_bearing_tokens() -> Result<(), Box<dyn std::error::Error>> {
    let directory = workspace()?;
    let output = pm_rust(
        &directory,
        &["https://fixture:test-password@example.invalid"],
    )?;
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8(output.stderr)?;
    assert!(!stderr.contains("test-password"));
    assert!(!stderr.contains("fixture:"));
    assert!(stderr.contains("[redacted]@example.invalid"));
    Ok(())
}

/// Parser failures project asserted author credentials even before a workspace is opened.
#[test]
fn parser_diagnostics_project_only_actual_author_values() -> Result<(), Box<dyn std::error::Error>>
{
    let directory = workspace()?;
    let marker = "synthetic-marker";
    let bare = "fixture:synthetic-marker%40example.invalid";
    for (extra, expected) in [
        (vec!["--author", bare], "[redacted]"),
        (
            vec!["--author=fixture:synthetic-marker@example.invalid"],
            "[redacted]",
        ),
        (
            vec!["--author=https://fixture:synthetic-marker@example.invalid"],
            "[redacted]",
        ),
        (
            vec!["--author", "plain-author", "--description", bare],
            marker,
        ),
    ] {
        let mut args = vec!["create", "--title", "Fixture", "--priority", marker];
        args.extend(extra);
        let output = pm_rust(&directory, &args)?;
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8(output.stderr)?;
        assert!(
            stderr.contains(&format!("invalid value '{expected}'")),
            "{stderr}"
        );
        assert_eq!(stderr.contains(marker), expected == marker, "{stderr}");
    }
    expect_err(
        &directory,
        &[
            "create",
            "--title",
            "Fixture",
            "--",
            "--author=fixture:synthetic-marker%40example.invalid",
        ],
        "--author=fixture:synthetic-marker%40example.invalid",
    )?;
    expect_err(
        &directory,
        &[
            "files",
            "sample-one",
            "--add",
            "--author=fixture:synthetic-marker%40example.invalid",
            marker,
        ],
        "unexpected argument 'synthetic-marker'",
    )?;
    expect_err(
        &directory,
        &["create", "--title", "Fixture", "--author"],
        "a value is required for '--author",
    )?;
    let output = pm_rust(
        &directory,
        &[
            "close",
            "sample-one",
            "--author=fixture:synthetic-marker%40example.invalid",
            "--synthetic-marker",
        ],
    )?;
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8(output.stderr)?;
    assert!(stderr.contains("unexpected argument '--[redacted]'"));
    assert!(!stderr.contains(bare), "{stderr}");
    assert!(!stderr.contains(marker), "{stderr}");
    Ok(())
}

/// Stored credential authorities are withheld in JSON and human foreign-claim refusals.
#[test]
fn persisted_holder_credentials_never_reach_refusal_streams()
-> Result<(), Box<dyn std::error::Error>> {
    for secret in ["stored password", "a b", "quoted\" pass"] {
        let workspace = workspace()?;
        seed_item(&workspace)?;
        let holder = format!("https://fixture:{secret}@example.invalid");
        set_legacy_holder(
            &workspace.path().join(".agents/pm/tasks/sample-cli.toon"),
            &holder,
        )?;
        for format in [vec!["--json"], vec![]] {
            let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
                .current_dir(workspace.path())
                .args(["claim", "sample-cli", "--author", "beta"])
                .args(&format)
                .output()?;
            assert_eq!(output.status.code(), Some(4));
            let text = String::from_utf8_lossy(&output.stderr);
            assert!(!text.contains(secret));
            assert!(text.contains("https://[redacted]@example.invalid"));
            if format.is_empty() {
                assert!(text.contains("Held by: https://[redacted]@example.invalid"));
            } else {
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(&output.stderr)?["claimed_by"],
                    "https://[redacted]@example.invalid"
                );
            }
        }
    }
    Ok(())
}

/// Places a pre-admission holder in the canonical fixture without using a modern write API.
fn set_legacy_holder(
    path: &std::path::Path,
    holder: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut item: serde_json::Value = toon_format::decode_default(&fs::read_to_string(path)?)?;
    item["assignee"] = serde_json::json!(holder);
    fs::write(path, toon_format::encode_default(&item)?)?;
    Ok(())
}

/// Native positional reason text cannot redirect recovery away from the mutated workspace.
#[test]
fn positional_close_text_keeps_actual_recovery_scope() -> Result<(), Box<dyn std::error::Error>> {
    let root = workspace()?;
    seed_item(&root)?;
    let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
        .current_dir(root.path())
        .args([
            "close",
            "sample-cli",
            "--author",
            "cli-agent",
            "--validate-close",
            "off",
            "--json",
            "--",
            "--pm-path=other",
        ])
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    let hint = value["completion"]["hint"]
        .as_str()
        .ok_or("completion hint")?;
    assert!(hint.contains("pm update sample-cli --completed-at"));
    assert!(!hint.contains("other"));
    assert_eq!(
        pm_rust::Workspace::discover(root.path())?
            .get("sample-cli")?
            .metadata
            .status,
        "closed"
    );
    assert!(!root.path().join("other").exists());
    Ok(())
}

/// All URL credentials are projected in both refusal encodings, while public paths remain intact.
#[test]
fn multiple_url_credentials_never_reach_refusal_streams() -> Result<(), Box<dyn std::error::Error>>
{
    let root = workspace()?;
    seed_item(&root)?;
    expect_ok(&root, &["claim", "sample-cli", "--author", "cli-agent"])?;
    for (input, expected) in [
        (
            "https://first:alpha-secret@one.invalid/p https://second:beta-secret@two.invalid/q",
            "https://[redacted]@one.invalid/p https://[redacted]@two.invalid/q",
        ),
        (
            "https://first:alpha-secret@one.invalid/p,https://second:beta-secret@two.invalid/q",
            "https://[redacted]@one.invalid/p,https://[redacted]@two.invalid/q",
        ),
        (
            "https://first:alpha-secret@one.invalid;https://second:beta-secret@two.invalid",
            "https://[redacted]@one.invalid;https://[redacted]@two.invalid",
        ),
        (
            "https://www.npmjs.com/package/@scope/x https://u:p@host",
            "https://www.npmjs.com/package/@scope/x https://[redacted]@host",
        ),
        (
            "See https://public.invalid/docs and https://fixture:abc def@example.invalid",
            "See https://public.invalid/docs and https://[redacted]@example.invalid",
        ),
        (
            "https://user:abc/def+gh==@host/x",
            "https://[redacted]@host/x",
        ),
        (
            "https://user:long-lived-secret://tail@host.invalid",
            "https://[redacted]@host.invalid",
        ),
        (
            "https://www.npmjs.com/package/@scope/x",
            "https://www.npmjs.com/package/@scope/x",
        ),
    ] {
        for format in [vec![], vec!["--json"]] {
            let mut args = vec![
                "claim",
                "sample-cli",
                "--author",
                "beta",
                "--message",
                input,
            ];
            args.extend(&format);
            let output = pm_rust(&root, &args)?;
            assert_eq!(output.status.code(), Some(4));
            assert!(output.stdout.is_empty());
            let text = String::from_utf8(output.stderr)?;
            for secret in [
                "alpha-secret",
                "beta-secret",
                "abc def",
                "abc/def",
                "long-lived-secret",
            ] {
                assert!(!text.contains(secret), "{args:?}");
            }
            if format.is_empty() {
                assert!(text.contains(expected));
            } else {
                let value: serde_json::Value = serde_json::from_str(&text)?;
                let args = value["recovery"]["normalized_args"]
                    .as_array()
                    .ok_or("normalized args")?;
                let message = args
                    .iter()
                    .position(|arg| arg == "--message")
                    .ok_or("message flag")?;
                assert_eq!(args[message + 1], expected);
                if input == expected {
                    assert!(!text.contains("restore them before replaying"));
                    assert!(text.contains(input));
                }
            }
        }
    }
    Ok(())
}

/// A stored blocker title enrolls its credentials before either refusal stream is rendered.
#[test]
fn round5_stored_blocker_credentials_never_reach_refusal_streams()
-> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    seed_item(&workspace)?;
    let root = workspace.path().join(".agents/pm");
    let mut own = pm_rust::Workspace::discover(workspace.path())?.get("sample-cli")?;
    let mut gate = own.clone();
    gate.metadata.id = "sample-gate".to_owned();
    gate.metadata.title =
        "https://user:long-lived-secret://tail@host.invalid copied long-lived-secret://tail"
            .to_owned();
    own.metadata
        .extra
        .insert("blocked_by".to_owned(), serde_json::json!("sample-gate"));
    let paths = [
        root.join("tasks/sample-cli.toon"),
        root.join("tasks/sample-gate.toon"),
    ];
    for (path, item) in paths.iter().zip([&own, &gate]) {
        fs::write(path, toon_format::encode_default(item)?)?;
    }
    let before = paths.iter().map(fs::read).collect::<Result<Vec<_>, _>>()?;
    for format in [vec!["--json"], vec![]] {
        let mut args = vec!["claim", "sample-cli", "--start", "--author", "beta"];
        args.extend(format);
        let output = pm_rust(&workspace, &args)?;
        assert_eq!(output.status.code(), Some(4));
        assert!(output.stdout.is_empty());
        let text = String::from_utf8(output.stderr)?;
        assert!(!text.contains("long-lived-secret"));
        assert!(text.contains("https://[redacted]@host.invalid copied [redacted]"));
        for (path, bytes) in paths.iter().zip(&before) {
            assert_eq!(&fs::read(path)?, bytes);
        }
    }
    Ok(())
}

/// Parser diagnostics project credentials on both help stdout and refusal stderr.
#[test]
fn round5_parser_credential_projection_covers_both_streams()
-> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    let help = pm_rust(
        &workspace,
        &[
            "claim",
            "--help",
            "--author",
            "https://u:author@host.invalid",
        ],
    )?;
    assert!(help.status.success());
    assert!(help.stderr.is_empty());
    assert!(String::from_utf8(help.stdout)?.contains("[redacted]"));
    let refusal = pm_rust(&workspace, &["https://u:long-secret@host.invalid"])?;
    assert_eq!(refusal.status.code(), Some(2));
    assert!(refusal.stdout.is_empty());
    let text = String::from_utf8(refusal.stderr)?;
    assert!(text.contains("[redacted]"));
    assert!(!text.contains("long-secret"));
    Ok(())
}

/// Both legacy intent and canonical cost omissions keep their machine receipt and exit two.
#[test]
fn round5_list_budget_omissions_keep_their_exit_contract() -> Result<(), Box<dyn std::error::Error>>
{
    let workspace = workspace()?;
    seed_item(&workspace)?;
    let native = pm_rust::Workspace::discover(workspace.path())?;
    let mut item = native.get("sample-cli")?;
    item.metadata.title = "x".repeat(20_000);
    let path = workspace.path().join(".agents/pm/tasks/sample-cli.toon");
    fs::write(&path, toon_format::encode_default(&item)?)?;
    let before = fs::read(&path)?;
    for (args, key) in [
        (
            vec!["list", "--json", "--output-budget", "1"],
            "output_budget_exceeded",
        ),
        (
            vec!["list", "--json", "--for", "triage", "--token-budget", "256"],
            "budget_exceeded",
        ),
    ] {
        let output = pm_rust(&workspace, &args)?;
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stderr.is_empty());
        let receipt: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(receipt[key]["omitted_result"], true);
        assert_eq!(fs::read(&path)?, before);
    }
    Ok(())
}

/// Creates a pipe with no readers before the child process exists.
fn closed_stdout() -> std::io::Result<std::io::PipeWriter> {
    let (reader, writer) = std::io::pipe()?;
    drop(reader);
    Ok(writer)
}

/// The delivery-failure invariant exists before scheduling any child.
#[test]
fn round7_closed_pipe_precedes_child_creation() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write as _;
    let mut writer = closed_stdout()?;
    assert_eq!(
        writer
            .write_all(b"receipt")
            .err()
            .ok_or("pipe remained readable")?
            .kind(),
        std::io::ErrorKind::BrokenPipe
    );
    Ok(())
}

/// Stored titles and positional comments/reasons share decorated-userinfo privacy on both streams.
#[test]
fn round10_decorated_credentials_never_reach_refusal_streams()
-> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    seed_item(&workspace)?;
    let root = workspace.path().join(".agents/pm");
    let own_path = root.join("tasks/sample-cli.toon");
    let mut own = pm_rust::Workspace::discover(workspace.path())?.get("sample-cli")?;
    let mut gate = own.clone();
    gate.metadata.id = "sample-gate".to_owned();
    own.metadata
        .extra
        .insert("blocked_by".to_owned(), serde_json::json!("sample-gate"));
    own.metadata
        .extra
        .insert("assignee".to_owned(), serde_json::json!("alpha"));
    fs::write(&own_path, toon_format::encode_default(&own)?)?;
    // Governance refuses comment/close before persisting their decorated input.
    let settings = root.join("settings.json");
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&settings)?)?;
    value["governance"] = serde_json::json!({"preset":"custom","ownership_enforcement":"strict"});
    fs::write(settings, serde_json::to_vec(&value)?)?;
    for (source, expected) in [
        (
            "Gate: https://stored user@host.invalid",
            "Gate: https://[redacted]@host.invalid",
        ),
        (
            "Gate: https://host.invalid and user@example.invalid",
            "Gate: https://host.invalid and user@example.invalid",
        ),
    ] {
        gate.metadata.title = source.to_owned();
        fs::write(
            root.join("tasks/sample-gate.toon"),
            toon_format::encode_default(&gate)?,
        )?;
        for json in [false, true] {
            let mut formats = vec![];
            if json {
                formats.push("--json");
            }
            for mut args in [
                vec!["claim", "sample-cli", "--start", "--author", "alpha"],
                vec!["comment", "sample-cli", source, "--author", "beta"],
                vec!["close", "sample-cli", source, "--author", "beta"],
            ] {
                if json && args[0] == "comment" {
                    continue;
                }
                args.extend(&formats);
                let before = fs::read(&own_path)?;
                let output = pm_rust(&workspace, &args)?;
                assert!(!output.status.success(), "{args:?}");
                assert!(output.stdout.is_empty());
                let text = String::from_utf8(output.stderr)?;
                assert!(text.contains(expected), "{args:?}: {text}");
                if source.contains("stored user") {
                    assert!(!text.contains("stored user"));
                }
                assert_eq!(fs::read(&own_path)?, before);
            }
        }
    }
    Ok(())
}

/// An executable blocker-removal step targets the selected tracker even when IDs overlap.
#[test]
fn round10_scoped_next_step_cannot_mutate_default_tracker() -> Result<(), Box<dyn std::error::Error>>
{
    let default = workspace()?;
    let selected = workspace()?;
    for tracker in [&default, &selected] {
        seed_item(tracker)?;
        let store = pm_rust::Workspace::discover(tracker.path())?;
        let mut own = store.get("sample-cli")?;
        let mut gate = own.clone();
        gate.metadata.id = "sample-gate".to_owned();
        own.metadata
            .extra
            .insert("blocked_by".to_owned(), serde_json::json!("sample-gate"));
        for item in [&own, &gate] {
            fs::write(
                store
                    .pm_root()
                    .join(format!("tasks/{}.toon", item.metadata.id)),
                toon_format::encode_default(item)?,
            )?;
        }
    }
    let target = selected.path().join(".agents/pm");
    let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
        .current_dir(default.path())
        .arg("--pm-path")
        .arg(&target)
        .args([
            "claim",
            "sample-cli",
            "--start",
            "--author",
            "beta",
            "--json",
        ])
        .output()?;
    assert_eq!(output.status.code(), Some(4));
    let refusal: serde_json::Value = serde_json::from_slice(&output.stderr)?;
    let expected = format!(
        "pm --pm-path {} update sample-cli --unset blocked_by",
        pm_rust::quote_command_arg(&target.to_string_lossy())
    );
    assert!(
        refusal["next_steps"]
            .as_array()
            .ok_or("steps")?
            .iter()
            .any(|s| s == &expected)
    );
    let default_item = default.path().join(".agents/pm/tasks/sample-cli.toon");
    let default_history = default.path().join(".agents/pm/history/sample-cli.jsonl");
    let before = (fs::read(&default_item)?, fs::read(&default_history)?);
    let Some(published) = published_cli::published_cli_or_skip("scoped executable next step")
    else {
        return Ok(());
    };
    let mut command = published_cli::oracle_command(
        std::env::var("PM_NODE_INTERPRETER").unwrap_or_else(|_| "node".to_owned()),
    );
    let output = command
        .env("DO_NOT_TRACK", "1")
        .arg(published.entry)
        .current_dir(default.path())
        .arg("--pm-path")
        .arg(&target)
        .args([
            "update",
            "sample-cli",
            "--unset",
            "blocked_by",
            "--author",
            "beta",
            "--json",
        ])
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        (fs::read(default_item)?, fs::read(default_history)?),
        before
    );
    assert!(
        pm_rust::Workspace::discover(selected.path())?
            .get("sample-cli")?
            .metadata
            .extra
            .get("blocked_by")
            .is_none()
    );
    Ok(())
}

/// Seeds two non-git trackers with the same issue ID for recovery execution checks.
fn overlapping_issue_trackers() -> Result<(TempDir, TempDir), Box<dyn std::error::Error>> {
    let default = workspace()?;
    let selected = workspace()?;
    for tracker in [&default, &selected] {
        expect_ok(
            tracker,
            &[
                "create",
                "--id",
                "sample-one",
                "--title",
                "Scope collision control",
                "--type",
                "Issue",
                "--author",
                "cli-agent",
            ],
        )?;
    }
    Ok((default, selected))
}

/// Executing the scoped retry closes the selected overlapping ID and leaves the default untouched.
#[test]
fn round11_scoped_close_retry_executes_only_selected_tracker()
-> Result<(), Box<dyn std::error::Error>> {
    let (default, selected) = overlapping_issue_trackers()?;
    let untouched = default.path().join(".agents/pm");
    let before = (
        fs::read(untouched.join("issues/sample-one.toon"))?,
        fs::read(untouched.join("history/sample-one.jsonl"))?,
    );
    let scope = selected
        .path()
        .join(".agents/pm")
        .to_string_lossy()
        .into_owned();
    let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
        .current_dir(default.path())
        .args([
            "--pm-path",
            &scope,
            "close",
            "sample-one",
            "--validate-close",
            "strict",
            "--json",
            "--",
            "--pm-path=literal",
        ])
        .output()?;
    assert_eq!(
        output.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let refusal: serde_json::Value = serde_json::from_slice(&output.stderr)?;
    for key in ["normalized_args", "suggested_retry_args"] {
        let values = refusal["recovery"][key]
            .as_array()
            .ok_or("missing recovery argv")?;
        assert_eq!(
            &values[..2],
            &[serde_json::json!("--pm-path"), serde_json::json!(scope)]
        );
        assert_eq!(values.last(), Some(&serde_json::json!("--pm-path=literal")));
    }
    let expected = format!("pm --pm-path {} close ", pm_rust::quote_command_arg(&scope));
    for key in ["attempted_command", "suggested_retry"] {
        assert!(
            refusal["recovery"][key]
                .as_str()
                .ok_or("command")?
                .starts_with(&expected)
        );
    }
    let retry = refusal["recovery"]["suggested_retry_args"]
        .as_array()
        .ok_or("retry")?
        .iter()
        .map(|value| {
            value.as_str().ok_or("argument").map(|text| {
                if text == "<value>" {
                    "Verified evidence".to_owned()
                } else {
                    text.to_owned()
                }
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let closed = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
        .current_dir(default.path())
        .args(&retry)
        .output()?;
    assert!(
        closed.status.success(),
        "{}",
        String::from_utf8_lossy(&closed.stderr)
    );
    assert_eq!(
        pm_rust::Workspace::discover(selected.path())?
            .get("sample-one")?
            .metadata
            .status,
        "closed"
    );
    assert_eq!(
        pm_rust::Workspace::discover(selected.path())?
            .get("sample-one")?
            .metadata
            .extra["close_reason"],
        "--pm-path=literal"
    );
    assert_eq!(
        (
            fs::read(untouched.join("issues/sample-one.toon"))?,
            fs::read(untouched.join("history/sample-one.jsonl"))?
        ),
        before
    );
    Ok(())
}

#[path = "support/refusal_corpus.rs"]
mod refusal_corpus;

/// Validates whole-value identity admission and projection of older stored holders.
#[test]
fn round11_stored_holder_and_public_retry_boundaries() -> Result<(), Box<dyn std::error::Error>> {
    for (holder, expected) in [
        (
            "https://stored and private-token@host.invalid",
            "https://[redacted]@host.invalid",
        ),
        (
            "https://host.invalid or user@example.invalid",
            "https://[redacted]@example.invalid",
        ),
        (
            "Context: https://host.invalid/path@ref",
            "Context:[redacted]@ref",
        ),
        (
            "https://host.invalid/path@ref",
            "https://host.invalid/path@ref",
        ),
        (
            "https://host.invalid/path user@example.invalid",
            "https://host.invalid/path user@example.invalid",
        ),
    ] {
        let tracker = workspace()?;
        seed_item(&tracker)?;
        let root = tracker.path().join(".agents/pm");
        let item = root.join("tasks/sample-cli.toon");
        let history = root.join("history/sample-cli.jsonl");
        if holder == expected {
            expect_ok(&tracker, &["claim", "sample-cli", "--author", holder])?;
        } else {
            let before = (fs::read(&item)?, fs::read(&history)?);
            let output = pm_rust(
                &tracker,
                &[
                    "claim",
                    "sample-cli",
                    "--author",
                    holder,
                    "--force",
                    "--json",
                ],
            )?;
            assert_eq!(output.status.code(), Some(2));
            let refusal: serde_json::Value = serde_json::from_slice(&output.stderr)?;
            assert_eq!(refusal["code"], "invalid_argument_value");
            assert_eq!((fs::read(&item)?, fs::read(&history)?), before);
            set_legacy_holder(&item, holder)?;
        }
        let before = (fs::read(&item)?, fs::read(&history)?);
        for json in [false, true] {
            let mut args = vec!["claim", "sample-cli", "--author", "beta"];
            if json {
                args.push("--json");
            }
            let output = pm_rust(&tracker, &args)?;
            assert_eq!(output.status.code(), Some(4));
            assert!(output.stdout.is_empty());
            if json {
                let refusal: serde_json::Value = serde_json::from_slice(&output.stderr)?;
                assert_eq!(refusal["claimed_by"], expected, "{holder}");
            } else {
                let text = String::from_utf8(output.stderr)?;
                assert!(text.contains(&format!("Held by: {expected}")), "{text}");
            }
            assert_eq!((fs::read(&item)?, fs::read(&history)?), before);
        }
    }
    Ok(())
}

/// The same-close retry preserves public URL prose in positional closing reasons.
#[test]
fn round11_public_prose_process_keeps_retry() -> Result<(), Box<dyn std::error::Error>> {
    let tracker = workspace()?;
    expect_ok(
        &tracker,
        &[
            "create",
            "--id",
            "sample-holder",
            "--title",
            "Closing fixture",
            "--type",
            "Issue",
            "--author",
            "alpha",
        ],
    )?;
    let root = tracker.path().join(".agents/pm");
    let item = root.join("issues/sample-holder.toon");
    let history = root.join("history/sample-holder.jsonl");
    let before = (fs::read(&item)?, fs::read(&history)?);
    let mut mismatches = Vec::new();
    for &(input, expected) in refusal_corpus::AUTHORITIES
        .iter()
        .chain(refusal_corpus::COPIED_PASSWORDS)
    {
        for &prefix in refusal_corpus::DECORATIONS {
            let reason = format!("{prefix}{input}");
            let expected = format!("{prefix}{expected}");
            let private = reason != expected;
            for json in [false, true] {
                let mut close = vec![
                    "close",
                    "sample-holder",
                    "--author",
                    "alpha",
                    "--validate-close",
                    "strict",
                ];
                if json {
                    close.push("--json");
                }
                close.extend(["--", &reason]);
                let output = pm_rust(&tracker, &close)?;
                assert_eq!(output.status.code(), Some(2));
                assert!(output.stdout.is_empty());
                let text = String::from_utf8(output.stderr)?;
                let encoded = if json {
                    serde_json::to_string(&expected)?
                } else {
                    pm_rust::quote_command_arg(&expected)
                };
                if !text.contains(&expected) && !text.contains(&encoded) {
                    mismatches.push(format!("close projection json={json}: {reason}"));
                }
                if private {
                    assert_private_close_text_withheld(&text, &reason, input)?;
                }
                if json {
                    let payload: serde_json::Value = serde_json::from_str(&text)?;
                    for key in ["suggested_retry", "suggested_retry_args"] {
                        if payload["recovery"].get(key).is_none() != private {
                            mismatches.push(format!("JSON {key}: {reason}"));
                        }
                    }
                } else if text.contains("Run: pm ") == private {
                    mismatches.push(format!("human retry: {reason}"));
                }
                assert_eq!((fs::read(&item)?, fs::read(&history)?), before);
            }
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    Ok(())
}

/// Checks the entire refusal for raw and serialized credential fragments.
fn assert_private_close_text_withheld(
    stderr: &str,
    reason: &str,
    input: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let (_, url) = input.split_once("://").ok_or("private fixture URL")?;
    let (userinfo, _) = url.split_once("@host.invalid").ok_or("private userinfo")?;
    let mut fragments = vec![reason, input, userinfo];
    if let Some((user, password)) = userinfo.split_once(':') {
        fragments.extend([user, password].into_iter().filter(|part| part.len() >= 6));
    }
    for fragment in fragments {
        let serialized = serde_json::to_string(fragment)?;
        let escaped = serialized.trim_matches('"');
        let quoted = pm_rust::quote_command_arg(fragment);
        for spelling in [fragment, escaped, quoted.as_str()] {
            assert!(
                !stderr.contains(spelling),
                "close refusal leaked {spelling:?}: {stderr}"
            );
        }
    }
    Ok(())
}

/// Quoted message arguments register slash passwords before projecting copied values.
#[test]
fn round12_quoted_message_copies_are_redacted() -> Result<(), Box<dyn std::error::Error>> {
    let tracker = workspace()?;
    seed_item(&tracker)?;
    expect_ok(
        &tracker,
        &["claim", "sample-cli", "--author", "alpha", "--force"],
    )?;
    for &(input, _) in refusal_corpus::COPIED_PASSWORDS {
        for json in [false, true] {
            let mut args = vec![
                "claim",
                "sample-cli",
                "--author",
                "beta",
                "--message",
                input,
            ];
            if json {
                args.push("--json");
            }
            let output = pm_rust(&tracker, &args)?;
            assert_eq!(output.status.code(), Some(4));
            let text = String::from_utf8(output.stderr)?;
            assert!(text.contains("[redacted]"));
            assert!(!text.contains("443/secret"), "{text}");
        }
    }
    Ok(())
}

/// Real stored-row diagnostics redact enrolled copies in both requested refusal modes.
#[test]
fn round15_stored_duplicate_diagnostics_never_leak() -> Result<(), Box<dyn std::error::Error>> {
    use refusal_corpus as corpus;
    let tracker = workspace()?;
    for id in ["sample-first", "sample-second"] {
        expect_ok(
            &tracker,
            &[
                "create", "--id", id, "--title", "Fixture", "--type", "Task", "--author", "alpha",
            ],
        )?;
    }
    let paths = ["sample-first", "sample-second"]
        .map(|id| tracker.path().join(format!(".agents/pm/tasks/{id}.toon")));
    let baseline: serde_json::Value = toon_format::decode_default(&fs::read_to_string(&paths[0])?)?;
    for (text, secret) in corpus::DIAGNOSTICS
        .iter()
        .map(|(text, secret)| (*text, Some(*secret)))
        .chain(corpus::PUBLIC_DIAGNOSTICS.iter().map(|text| (*text, None)))
    {
        let mut document = baseline.clone();
        document["id"] = serde_json::json!(text);
        for path in &paths {
            fs::write(path, toon_format::encode_default(&document)?)?;
        }
        for json in [false, true] {
            let args = if json {
                vec!["deps", "sample-first", "--json"]
            } else {
                vec!["deps", "sample-first"]
            };
            let output = pm_rust(&tracker, &args)?;
            let diagnostic = String::from_utf8(output.stderr)?;
            assert_eq!(output.status.code(), Some(2), "{diagnostic}");
            assert!(diagnostic.contains("duplicate pm item id"));
            if let Some(secret) = secret {
                assert!(
                    !diagnostic.contains(secret),
                    "stored credential copy must not reach stderr"
                );
                assert!(diagnostic.contains("[redacted]"));
            } else {
                assert!(diagnostic.contains(text));
            }
            for path in &paths {
                assert_eq!(
                    fs::read_to_string(path)?,
                    toon_format::encode_default(&document)?
                );
            }
        }
    }
    Ok(())
}

/// Username-as-token copies are hidden in structured and human invocation recovery.
#[test]
fn round16_username_copies_json() -> Result<(), Box<dyn std::error::Error>> {
    userinfo_component_refusals(true)
}

/// Human recovery shares the same registry and preserves ordinary words containing short names.
#[test]
fn round16_username_copies_human() -> Result<(), Box<dyn std::error::Error>> {
    userinfo_component_refusals(false)
}

/// Exercises actual ownership refusals and stored duplicate diagnostics without credential argv.
fn userinfo_component_refusals(json: bool) -> Result<(), Box<dyn std::error::Error>> {
    let tracker = workspace()?;
    seed_item(&tracker)?;
    expect_ok(
        &tracker,
        &["claim", "sample-cli", "--author", "alpha", "--force"],
    )?;
    let root = tracker.path().join(".agents/pm");
    let item = root.join("tasks/sample-cli.toon");
    let history = root.join("history/sample-cli.jsonl");
    let original = (fs::read(&item)?, fs::read(&history)?);
    for &(url, message, expected) in refusal_corpus::USERINFO_COMPONENTS {
        let input = format!("{url} copied {message}");
        let projected = format!("https://[redacted]@host.invalid copied {expected}");
        let mut args = vec![
            "claim",
            "sample-cli",
            "--author",
            "beta",
            "--message",
            &input,
        ];
        if json {
            args.push("--json");
        }
        let output = pm_rust(&tracker, &args)?;
        assert_eq!(output.status.code(), Some(4));
        assert!(output.stdout.is_empty());
        let text = String::from_utf8(output.stderr)?;
        if json {
            let payload: serde_json::Value = serde_json::from_str(&text)?;
            let arguments = payload["recovery"]["normalized_args"]
                .as_array()
                .ok_or("arguments")?;
            let message_index = arguments
                .iter()
                .position(|value| value == "--message")
                .ok_or("message argument")?
                + 1;
            assert_eq!(arguments[message_index], projected);
            let expected_args = arguments
                .iter()
                .filter_map(serde_json::Value::as_str)
                .collect::<Vec<_>>();
            assert_eq!(
                payload["recovery"]["attempted_command"],
                pm_rust::render_pm_command(expected_args)
            );
        } else {
            assert!(
                text.contains(&pm_rust::quote_command_arg(&projected)),
                "{text}"
            );
        }
        assert_eq!((fs::read(&item)?, fs::read(&history)?), original);
    }
    Ok(())
}

/// Stored duplicate diagnostics redact username copies in requested JSON output.
#[test]
fn round16_stored_username_copies_json() -> Result<(), Box<dyn std::error::Error>> {
    stored_userinfo_component_diagnostics(true)
}

/// Stored duplicate diagnostics redact username copies in human output.
#[test]
fn round16_stored_username_copies_human() -> Result<(), Box<dyn std::error::Error>> {
    stored_userinfo_component_diagnostics(false)
}

/// Exercises stored-text sources with no URL in argv and preserves both historical rows.
fn stored_userinfo_component_diagnostics(json: bool) -> Result<(), Box<dyn std::error::Error>> {
    let tracker = workspace()?;
    seed_item(&tracker)?;
    let root = tracker.path().join(".agents/pm");
    let item = root.join("tasks/sample-cli.toon");
    let baseline: serde_json::Value = toon_format::decode_default(&fs::read_to_string(&item)?)?;
    let second = root.join("tasks/sample-second.toon");
    for &(url, message, expected) in refusal_corpus::USERINFO_COMPONENTS {
        let source = format!("{url} copied {message}");
        let projected = format!("https://[redacted]@host.invalid copied {expected}");
        let mut value = baseline.clone();
        value["id"] = serde_json::json!(source);
        let document = toon_format::encode_default(&value)?;
        for path in [&item, &second] {
            fs::write(path, &document)?;
        }
        let mut args = vec!["deps", "sample-cli"];
        if json {
            args.push("--json");
        }
        let output = pm_rust(&tracker, &args)?;
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        let text = String::from_utf8(output.stderr)?;
        assert!(text.contains("duplicate pm item id"));
        assert!(text.contains(&projected), "{text}");
        for path in [&item, &second] {
            assert_eq!(fs::read_to_string(path)?, document);
        }
    }
    Ok(())
}

/// The message's credential URL cannot consume later public email text in JSON recovery.
#[test]
fn round17_email_invocation_json() -> Result<(), Box<dyn std::error::Error>> {
    email_boundary_refusals(true, false)
}
/// Human attempted commands preserve public email text while masking copied passwords.
#[test]
fn round17_email_invocation_human() -> Result<(), Box<dyn std::error::Error>> {
    email_boundary_refusals(false, false)
}
/// Stored diagnostic text registers the password before a later email, without URL argv.
#[test]
fn round17_email_stored_json() -> Result<(), Box<dyn std::error::Error>> {
    email_boundary_refusals(true, true)
}
/// The human fallback uses the same shared stored-source corpus and boundary.
#[test]
fn round17_email_stored_human() -> Result<(), Box<dyn std::error::Error>> {
    email_boundary_refusals(false, true)
}
/// Runs the actual binary against a plain tracker, keeping both positive and public controls.
fn email_boundary_refusals(json: bool, stored: bool) -> Result<(), Box<dyn std::error::Error>> {
    let tracker = workspace()?;
    seed_item(&tracker)?;
    expect_ok(
        &tracker,
        &["claim", "sample-cli", "--author", "alpha", "--force"],
    )?;
    let root = tracker.path().join(".agents/pm");
    let item = root.join("tasks/sample-cli.toon");
    let history = root.join("history/sample-cli.jsonl");
    let original = (fs::read(&item)?, fs::read(&history)?);
    let baseline: serde_json::Value = toon_format::decode_default(&fs::read_to_string(&item)?)?;
    for &(input, expected) in refusal_corpus::EMAIL_AFTER_CREDENTIALS
        .iter()
        .chain(refusal_corpus::NEIGHBORING_URLS)
        .chain(refusal_corpus::BOUNDED_URL_AUTHORITIES)
        .chain(refusal_corpus::UNMATCHED_NEIGHBOR_QUOTES)
    {
        if stored {
            let mut value = baseline.clone();
            value["id"] = serde_json::json!(input);
            let document = toon_format::encode_default(&value)?;
            let second = root.join("tasks/sample-second.toon");
            for path in [&item, &second] {
                fs::write(path, &document)?;
            }
            let mut args = vec!["deps", "sample-cli"];
            if json {
                args.push("--json");
            }
            let output = pm_rust(&tracker, &args)?;
            assert_eq!(output.status.code(), Some(2));
            assert!(output.stdout.is_empty());
            let text = String::from_utf8(output.stderr)?;
            assert!(text.contains("duplicate pm item id"));
            assert!(text.contains(expected), "{text}");
            for path in [&item, &second] {
                assert_eq!(fs::read_to_string(path)?, document);
            }
        } else {
            let mut args = vec![
                "claim",
                "sample-cli",
                "--author",
                "beta",
                "--message",
                input,
            ];
            if json {
                args.push("--json");
            }
            let output = pm_rust(&tracker, &args)?;
            assert_eq!(output.status.code(), Some(4));
            assert!(output.stdout.is_empty());
            let text = String::from_utf8(output.stderr)?;
            if json {
                let payload: serde_json::Value = serde_json::from_str(&text)?;
                let args = payload["recovery"]["normalized_args"]
                    .as_array()
                    .ok_or("arguments")?;
                let index = args
                    .iter()
                    .position(|value| value == "--message")
                    .ok_or("message")?
                    + 1;
                assert_eq!(args[index], expected);
                let args = args
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .collect::<Vec<_>>();
                assert_eq!(
                    payload["recovery"]["attempted_command"],
                    pm_rust::render_pm_command(args)
                );
            } else {
                assert!(
                    text.contains(&pm_rust::quote_command_arg(expected)),
                    "{text}"
                );
            }
            assert_eq!((fs::read(&item)?, fs::read(&history)?), original);
        }
    }
    Ok(())
}

/// Listing a collection ignores a private configured writer; edits still refuse before persistence.
#[test]
fn legacy_default_author_does_not_block_collection_reads() -> Result<(), Box<dyn std::error::Error>>
{
    let tracker = workspace()?;
    seed_item(&tracker)?;
    let retained = pm_rust(
        &tracker,
        &[
            "files",
            "sample-cli",
            "--add",
            "retained.rs",
            "--author",
            "configured-agent",
        ],
    )?;
    assert!(
        retained.status.success(),
        "{}",
        String::from_utf8_lossy(&retained.stderr)
    );
    let root = tracker.path().join(".agents/pm");
    let path = root.join("settings.json");
    let mut settings: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
    settings["author_default"] =
        serde_json::json!("https://fixture:synthetic-secret@example.invalid");
    fs::write(&path, settings.to_string())?;
    let item = root.join("tasks/sample-cli.toon");
    let history = root.join("history/sample-cli.jsonl");
    let session = root.join("runtime/session.json");
    let snapshot = || -> std::io::Result<_> {
        let state = match fs::read(&session) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        Ok((fs::read(&item)?, fs::read(&history)?, state))
    };
    for (args, exit) in [
        (vec!["files", "sample-cli", "--json"], 0),
        (vec!["files", "sample-cli", "--add", "file.rs", "--json"], 2),
        (
            vec!["files", "sample-cli", "--remove", "retained.rs", "--json"],
            2,
        ),
        (vec!["claim", "sample-cli", "--json"], 2),
    ] {
        let before = snapshot()?;
        let out = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
            .current_dir(tracker.path())
            .env_remove("PM_AUTHOR")
            .args(&args)
            .output()?;
        assert_eq!(out.status.code(), Some(exit));
        assert!(!String::from_utf8_lossy(&out.stderr).contains("synthetic-secret"));
        assert_eq!(snapshot()?, before, "{args:?}");
        if exit == 2 {
            let refusal: serde_json::Value = serde_json::from_slice(&out.stderr)?;
            assert!(
                refusal["required"]
                    .as_str()
                    .ok_or("required")?
                    .contains("Set author_default")
            );
            assert!(
                refusal["next_steps"]
                    .to_string()
                    .contains("with author_default set")
            );
        }
    }
    settings["author_default"] = serde_json::json!("configured-agent");
    fs::write(path, settings.to_string())?;
    let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
        .current_dir(tracker.path())
        .env_remove("PM_AUTHOR")
        .args(["claim", "sample-cli", "--json"])
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let item = pm_rust::Workspace::discover(tracker.path())?.get("sample-cli")?;
    assert_eq!(item.metadata.extra["assignee"], "configured-agent");
    Ok(())
}

/// CLI projection retains the private holder long enough to scrub copied command arguments.
#[test]
fn stored_holder_scrubs_copies_in_recovery() -> Result<(), Box<dyn std::error::Error>> {
    let tracker = workspace()?;
    seed_item(&tracker)?;
    for (holder, projected) in [
        (
            "https://fixture:synthetic-secret@example.invalid",
            "https://[redacted]@example.invalid",
        ),
        (
            "custom:fixture:synthetic-secret%40example.invalid",
            "custom:[redacted]%40example.invalid",
        ),
    ] {
        set_legacy_holder(
            &tracker.path().join(".agents/pm/tasks/sample-cli.toon"),
            holder,
        )?;
        let output = pm_rust(
            &tracker,
            &[
                "claim",
                "sample-cli",
                "--author",
                "beta",
                "--message",
                "copied synthetic-secret",
                "--json",
            ],
        )?;
        assert_eq!(output.status.code(), Some(4));
        let receipt: serde_json::Value = serde_json::from_slice(&output.stderr)?;
        assert_eq!(receipt["claimed_by"], projected);
        assert!(!receipt.to_string().contains("synthetic-secret"));
    }
    Ok(())
}

/// Replaying the scoped restore command after an indexed removal only lists the remaining rows.
#[test]
#[allow(
    clippy::too_many_lines,
    reason = "SDK and CLI replay share the same two tracker fixtures"
)]
fn collection_restore_after_removal_is_read_only() -> Result<(), Box<dyn std::error::Error>> {
    let tracker = workspace()?;
    let elsewhere = workspace()?;
    seed_item(&tracker)?;
    seed_item(&elsewhere)?;
    let root = tracker.path().join(".agents/pm");
    for (project, commands) in [
        (&tracker, ["command=first", "command=second"]),
        (&elsewhere, ["command=unrelated", "command=wrong tracker"]),
    ] {
        expect_ok(
            project,
            &[
                "test",
                "sample-cli",
                "--add",
                commands[0],
                "--add",
                commands[1],
                "--author",
                "fixture",
            ],
        )?;
    }
    let selected = pm_rust::Workspace::discover(tracker.path())?;
    let receipt = selected.collection(
        "sample-cli",
        "tests",
        &pm_rust::CollectionOptions {
            author: "fixture".into(),
            remove_index: vec!["1".into()],
            ..Default::default()
        },
        tracker.path(),
    )?;
    let hint = receipt["omission_receipt"]["omitted_field_groups"][0]["restore_with"]
        .as_str()
        .ok_or("read command")?;
    let args = pm_rust::parse_command_args(hint).ok_or("read arguments")?;
    assert_eq!(args.len(), 5);
    assert_eq!(args[..2], ["pm", "--pm-path"]);
    assert_eq!(args[3..], ["test", "sample-cli"]);
    assert_eq!(
        fs::canonicalize(elsewhere.path().join(&args[2]))?,
        fs::canonicalize(&root)?
    );
    let snapshot = || -> std::io::Result<_> {
        Ok((
            fs::read(root.join("tasks/sample-cli.toon"))?,
            fs::read(root.join("history/sample-cli.jsonl"))?,
        ))
    };
    let before = snapshot()?;
    let read = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
        .current_dir(elsewhere.path())
        .args(&args[1..])
        .arg("--json")
        .output()?;
    assert!(read.status.success());
    let listed: serde_json::Value = serde_json::from_slice(&read.stdout)?;
    assert_eq!(listed["count"], 1);
    assert_eq!(listed["tests"][0]["command"], "second");
    assert_eq!(snapshot()?, before);
    expect_ok(
        &tracker,
        &[
            "test",
            "sample-cli",
            "--add",
            "command=third",
            "--author",
            "fixture",
        ],
    )?;
    let removal = pm_rust(
        &tracker,
        &[
            "test",
            "sample-cli",
            "--remove-index",
            "2",
            "--author",
            "fixture",
            "--json",
        ],
    )?;
    assert!(
        removal.status.success(),
        "{}",
        String::from_utf8_lossy(&removal.stderr)
    );
    let receipt: serde_json::Value = serde_json::from_slice(&removal.stdout)?;
    let group = &receipt["omission_receipt"]["omitted_field_groups"][0];
    assert_eq!(
        group["restore_guidance"],
        "Run this command from the original invocation directory."
    );
    let hint = group["restore_with"].as_str().ok_or("relative restore")?;
    let args = pm_rust::parse_command_args(hint).ok_or("relative read arguments")?;
    assert_eq!(args[2], ".agents/pm");
    let read = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
        .current_dir(tracker.path())
        .args(&args[1..])
        .arg("--json")
        .output()?;
    assert!(read.status.success());
    let listed: serde_json::Value = serde_json::from_slice(&read.stdout)?;
    assert_eq!(listed["tests"][0]["command"], "second");
    Ok(())
}

/// A relative tracker scope that looks like an option survives receipt replay.
#[test]
fn collection_restore_attaches_hyphen_leading_scope() -> Result<(), Box<dyn std::error::Error>> {
    let source = workspace()?;
    seed_item(&source)?;
    expect_ok(
        &source,
        &[
            "test",
            "sample-cli",
            "--add",
            "command=first",
            "--add",
            "command=second",
            "--author",
            "fixture",
        ],
    )?;
    let parent = tempfile::tempdir()?;
    let selected = parent.path().join("-selected");
    fs::rename(source.path(), &selected)?;
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_pm-rust"))
            .current_dir(parent.path())
            .args(args)
            .arg("--json")
            .output()
    };
    let removed = run(&[
        "--pm-path=-selected/.agents/pm",
        "test",
        "sample-cli",
        "--remove-index",
        "1",
        "--author",
        "fixture",
    ])?;
    assert!(
        removed.status.success(),
        "{}",
        String::from_utf8_lossy(&removed.stderr)
    );
    let receipt: serde_json::Value = serde_json::from_slice(&removed.stdout)?;
    let group = &receipt["omission_receipt"]["omitted_field_groups"][0];
    assert_eq!(
        group["restore_guidance"],
        "Run this command from the original invocation directory."
    );
    let args =
        pm_rust::parse_command_args(group["restore_with"].as_str().ok_or("restore command")?)
            .ok_or("restore arguments")?;
    assert_eq!(
        args,
        ["pm", "--pm-path=-selected/.agents/pm", "test", "sample-cli"]
    );
    let root = selected.join(".agents/pm");
    let snapshot = || -> std::io::Result<_> {
        Ok((
            fs::read(root.join("tasks/sample-cli.toon"))?,
            fs::read(root.join("history/sample-cli.jsonl"))?,
        ))
    };
    let before = snapshot()?;
    let listed = run(&args[1..].iter().map(String::as_str).collect::<Vec<_>>())?;
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let listed: serde_json::Value = serde_json::from_slice(&listed.stdout)?;
    assert_eq!(listed["count"], 1);
    assert_eq!(listed["tests"][0]["command"], "second");
    assert_eq!(snapshot()?, before);
    Ok(())
}

/// Native SDK and CLI note repairs replay from outside the selected operand directory.
#[test]
fn native_note_repair_replays_only_in_the_selected_tracker()
-> Result<(), Box<dyn std::error::Error>> {
    for (key, path, mode, native_option) in [
        ("files", "source.rs", "append", None),
        ("docs", "guide.md", "replace", None),
        ("files", "cli.rs", "replace", Some("--artifact-cwd=sub")),
        ("docs", "cli.md", "append", Some("--artifact-cwd=sub")),
        ("docs", "stable.md", "replace", Some("--append-stable")),
    ] {
        let (author, note) = match native_option {
            None => ("-fixture", "--json"),
            Some("--append-stable") => ("fixture", "ordinary note"),
            Some(_) => ("fixture", "-draft"),
        };
        let expected_note = if mode == "append" {
            format!("selected; {note}")
        } else {
            note.to_owned()
        };
        let cwd = workspace()?;
        let selected = workspace()?;
        seed_item(&cwd)?;
        seed_item(&selected)?;
        let root = cwd.path().join(".agents/pm");
        let snapshot = || -> std::io::Result<_> {
            Ok((
                fs::read(root.join("tasks/sample-cli.toon"))?,
                fs::read(root.join("history/sample-cli.jsonl"))?,
            ))
        };
        let before = snapshot()?;
        let workspace = pm_rust::Workspace::discover(selected.path())?;
        let invocation = selected.path().join("sub");
        fs::create_dir(&invocation)?;
        let invocation = invocation.canonicalize()?;
        let root_path = format!("sub/{path}");
        expect_ok(
            &selected,
            &[
                key,
                "sample-cli",
                "--add",
                &format!("path={root_path},note=selected"),
                "--add",
                &format!("path={path},note=selected"),
                "--add",
                "sub/obsolete.md",
                "--add",
                "obsolete.md",
                "--author=fixture",
            ],
        )?;
        let options = pm_rust::CollectionOptions {
            add: vec![path.to_owned()],
            remove: vec!["path=obsolete.md".to_owned()],
            author: author.to_owned(),
            note: Some(note.to_owned()),
            message: native_option.is_none().then(|| "-draft".to_owned()),
            ..Default::default()
        };
        let context = if let Some(flag) = native_option {
            native_note_cli_conflict(&selected, &invocation, key, flag, &options)?
        } else {
            let Err(pm_rust::PmRustError::CommandRefusal { context, .. }) =
                workspace.collection("sample-cli", key, &options, &invocation)
            else {
                return Err("expected an SDK note conflict".into());
            };
            context
        };
        let command = scoped_note_repair_command(&context, mode, workspace.pm_root(), &invocation)?;
        let executable = std::path::Path::new(env!("CARGO_BIN_EXE_pm-rust"))
            .with_file_name(format!("{}{}", command[0], std::env::consts::EXE_SUFFIX));
        let output = Command::new(executable)
            .current_dir(cwd.path())
            .args(&command[1..])
            .arg("--json")
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let receipt: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(receipt[key][0]["path"], root_path);
        assert_eq!(receipt[key][0]["note"], expected_note);
        assert_eq!(receipt["mutation_receipt"]["removed_count"], 1);
        assert_repair_metadata(&workspace, &command, &options)?;
        let item = workspace.get("sample-cli")?;
        let rows = item.metadata.extra[key].as_array().ok_or("linked rows")?;
        assert_eq!(rows.len(), 3);
        for (path, note) in [(path, "selected"), (&root_path, expected_note.as_str())] {
            assert!(
                rows.iter()
                    .any(|row| row["path"] == path && row["note"] == note)
            );
        }
        assert!(rows.iter().any(|row| row["path"] == "obsolete.md"));
        assert_eq!(snapshot()?, before);
    }
    Ok(())
}

/// An OS-only tracker spelling cannot produce note repairs for a different tracker.
#[cfg(target_os = "linux")]
#[test]
fn note_conflict_with_non_utf8_scope_withholds_replay() -> Result<(), Box<dyn std::error::Error>> {
    use std::ffi::{OsStr, OsString};
    use std::os::unix::ffi::OsStrExt as _;

    let parent = tempfile::tempdir()?;
    let raw_scope = OsStr::from_bytes(b"./selected-\xff");
    let utf8_scope = "./selected-\u{fffd}";
    for scope in [raw_scope, OsStr::new(utf8_scope)] {
        let fixture = workspace()?;
        seed_item(&fixture)?;
        expect_ok(
            &fixture,
            &[
                "files",
                "sample-cli",
                "--add",
                "path=source.rs,note=first",
                "--author=fixture",
            ],
        )?;
        fs::rename(fixture.keep(), parent.path().join(scope))?;
    }
    let refusal = |scope: &[&OsStr], extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_pm-rust"))
            .current_dir(parent.path())
            .args(scope)
            .args([
                "files",
                "sample-cli",
                "--add",
                "path=source.rs,note=second",
                "--author=fixture",
                "--json",
            ])
            .args(extra)
            .output()
    };
    let mut attached = OsString::from("--pm-path=");
    attached.push(raw_scope);
    for scope in [
        &[OsStr::new("--pm-path"), raw_scope][..],
        &[attached.as_os_str()][..],
    ] {
        let output = refusal(scope, &[])?;
        assert_eq!(output.status.code(), Some(4));
        let error: serde_json::Value = serde_json::from_slice(&output.stderr)?;
        assert_eq!(error["code"], "linked_artifact_note_conflict");
        assert!(
            error["recovery"].get("attempted_command").is_none(),
            "{error}"
        );
        assert!(error["recovery"].get("suggested_retry_args").is_none());
        assert!(
            error["next_steps"][0]
                .as_str()
                .is_some_and(|step| step.contains("Give the affected directory a UTF-8 name"))
        );
        assert_eq!(
            error["next_steps"]
                .as_array()
                .ok_or("manual guidance")?
                .len(),
            1
        );
    }

    let other_error = refusal(
        &[OsStr::new("--pm-path"), raw_scope],
        &["--note-conflict", "invalid"],
    )?;
    assert_eq!(other_error.status.code(), Some(2));
    let other_error: serde_json::Value = serde_json::from_slice(&other_error.stderr)?;
    assert_eq!(other_error["code"], "invalid_argument_value");

    let control = refusal(&[OsStr::new("--pm-path"), OsStr::new(utf8_scope)], &[])?;
    assert_eq!(control.status.code(), Some(4));
    let control: serde_json::Value = serde_json::from_slice(&control.stderr)?;
    let retry = control["recovery"]["suggested_retry_args"]
        .as_array()
        .ok_or("UTF-8 retry")?;
    assert_eq!(retry[0], "--pm-path");
    assert_eq!(retry[1], utf8_scope);
    for scope in [raw_scope, OsStr::new(utf8_scope)] {
        let selected = pm_rust::Workspace::discover(&parent.path().join(scope))?;
        assert_eq!(
            selected.get("sample-cli")?.metadata.extra["files"][0]["note"],
            "first"
        );
    }
    Ok(())
}

/// Checks that hyphen-leading values survive the command and the resulting history.
fn assert_repair_metadata(
    workspace: &pm_rust::Workspace,
    command: &[String],
    options: &pm_rust::CollectionOptions,
) -> Result<(), Box<dyn std::error::Error>> {
    let history = fs::read_to_string(workspace.pm_root().join("history/sample-cli.jsonl"))?;
    let last: serde_json::Value =
        serde_json::from_str(history.lines().last().ok_or("repair history")?)?;
    assert_eq!(last["author"], options.author);
    if options.author.starts_with('-') {
        assert!(command.contains(&format!("--author={}", options.author)));
        assert!(command.contains(&format!(
            "--note={}",
            options.note.as_deref().ok_or("note")?
        )));
    }
    if let Some(message) = &options.message {
        assert!(command.contains(&format!("--message={message}")));
        assert_eq!(last["message"], *message);
    }
    Ok(())
}

/// Leaving and reentering the project in the operand base keeps links nested.
#[test]
fn artifact_cwd_parent_traversal_preserves_the_operand_base()
-> Result<(), Box<dyn std::error::Error>> {
    let project = workspace()?;
    seed_item(&project)?;
    fs::create_dir(project.path().join("sub"))?;
    let name = project
        .path()
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .ok_or("project name")?;
    let parent_alias = format!("../{name}/sub");
    for (base, file) in [
        ("sub", "direct.rs"),
        (&parent_alias, "via-parent.rs"),
        ("sub/missing/..", "via-missing.rs"),
    ] {
        let output = pm_rust(
            &project,
            &[
                "files",
                "sample-cli",
                "--artifact-cwd",
                base,
                "--add",
                file,
                "--author=fixture",
                "--json",
            ],
        )?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let receipt: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(receipt["files"][0]["path"], format!("sub/{file}"));
    }
    Ok(())
}

/// A traversal error must not redirect a removal to a different artifact base.
#[cfg(unix)]
#[test]
fn artifact_cwd_symlink_loop_refusal_preserves_root_link() -> Result<(), Box<dyn std::error::Error>>
{
    let project = workspace()?;
    seed_item(&project)?;
    expect_ok(
        &project,
        &[
            "files",
            "sample-cli",
            "--add",
            "source.rs",
            "--author=fixture",
        ],
    )?;
    std::os::unix::fs::symlink("loop", project.path().join("loop"))?;
    std::os::unix::fs::symlink("missing", project.path().join("dangling"))?;
    assert!(project.path().join("loop/..").canonicalize().is_err());
    let root = project.path().join(".agents/pm");
    let item = root.join("tasks/sample-cli.toon");
    let history = root.join("history/sample-cli.jsonl");
    let before = (fs::read(&item)?, fs::read(&history)?);
    for base in [
        "loop/..",
        "loop",
        "loop/sub",
        "dangling/..",
        "dangling/sub/..",
    ] {
        let output = pm_rust(
            &project,
            &[
                "files",
                "sample-cli",
                "--artifact-cwd",
                base,
                "--remove",
                "source.rs",
                "--author=fixture",
                "--json",
            ],
        )?;
        let stderr = String::from_utf8(output.stderr)?;
        assert_eq!(output.status.code(), Some(2), "{stderr}");
        assert!(
            stderr.contains("--artifact-cwd must name a directory"),
            "{stderr}"
        );
        assert!(output.stdout.is_empty());
        assert_eq!((fs::read(&item)?, fs::read(&history)?), before);
    }
    Ok(())
}

/// Rejects an existing file as the artifact working directory before writing anything.
#[test]
fn artifact_cwd_file_refusal_preserves_item_and_history() -> Result<(), Box<dyn std::error::Error>>
{
    let project = workspace()?;
    seed_item(&project)?;
    fs::write(project.path().join("base.txt"), "file fixture")?;
    let item = project.path().join(".agents/pm/tasks/sample-cli.toon");
    let history = project.path().join(".agents/pm/history/sample-cli.jsonl");
    let before = (fs::read(&item)?, fs::read(&history)?);
    for base in ["base.txt", "base.txt/sub"] {
        let output = pm_rust(
            &project,
            &[
                "files",
                "sample-cli",
                "--artifact-cwd",
                base,
                "--add",
                "source.rs",
                "--author=fixture",
                "--json",
            ],
        )?;
        let stderr = String::from_utf8(output.stderr)?;
        assert_eq!(output.status.code(), Some(2), "{stderr}");
        assert!(
            stderr.contains("--artifact-cwd must name a directory"),
            "{stderr}"
        );
        assert!(output.stdout.is_empty());
        assert_eq!((fs::read(&item)?, fs::read(&history)?), before);
    }
    let output = pm_rust(
        &project,
        &[
            "files",
            "sample-cli",
            "--artifact-cwd",
            "missing/sub",
            "--add",
            "source.rs",
            "--author=fixture",
            "--json",
        ],
    )?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(receipt["files"][0]["path"], "missing/sub/source.rs");
    Ok(())
}

/// A declared flag cannot supply a missing directory, even before an otherwise valid edit.
#[test]
fn artifact_cwd_requires_an_attached_flag_shaped_value() -> Result<(), Box<dyn std::error::Error>> {
    let project = workspace()?;
    seed_item(&project)?;
    let root = project.path().join(".agents/pm");
    let snapshot = || -> std::io::Result<_> {
        Ok((
            fs::read(root.join("tasks/sample-cli.toon"))?,
            fs::read(root.join("history/sample-cli.jsonl"))?,
        ))
    };
    let before = snapshot()?;
    let add = [
        "files",
        "sample-cli",
        "--add",
        "source.rs",
        "--author=fixture",
    ];
    for flag in ["--json", "--force", "--help", "-m", "-draft"] {
        let output = pm_rust(&project, &[&add[..], &["--artifact-cwd", flag]].concat())?;
        assert_eq!(output.status.code(), Some(2), "{flag}: {:?}", output.stderr);
        assert!(output.stdout.is_empty());
        assert_eq!(snapshot()?, before);
    }
    let output = pm_rust(
        &project,
        &[&add[..], &["--artifact-cwd=--json", "--json"]].concat(),
    )?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(receipt["files"][0]["path"], "--json/source.rs");
    Ok(())
}

/// The executable preserves collection note values without consuming declared flags.
#[test]
fn note_value_boundaries_preserve_declared_flags() -> Result<(), Box<dyn std::error::Error>> {
    let project = workspace()?;
    seed_item(&project)?;
    let root = project.path().join(".agents/pm");
    let snapshot = || -> std::io::Result<_> {
        Ok((
            fs::read(root.join("tasks/sample-cli.toon"))?,
            fs::read(root.join("history/sample-cli.jsonl"))?,
        ))
    };
    let before = snapshot()?;
    let add = [
        "files",
        "sample-cli",
        "--add",
        "source.rs",
        "--author=fixture",
    ];
    for flag in ["--", "--json", "--output-format", "--pm-path", "-m"] {
        let output = pm_rust(&project, &[&add[..], &["--note", flag]].concat())?;
        assert_eq!(output.status.code(), Some(2), "{flag}: {:?}", output.stderr);
        assert!(output.stdout.is_empty());
        assert_eq!(snapshot()?, before);
    }
    for (path, note) in [("dash.rs", "-"), ("source.rs", "plain")] {
        let output = pm_rust(
            &project,
            &[
                "files",
                "sample-cli",
                "--add",
                path,
                "--author=fixture",
                "--note",
                note,
                "--json",
            ],
        )?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let receipt: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(receipt["files"][0]["note"], note);
    }
    Ok(())
}

/// Native recovery commands replay the collection namespace carried by the refusal.
#[test]
fn native_item_collection_recovery_replays() -> Result<(), Box<dyn std::error::Error>> {
    for (collection, native_flag) in [
        ("files", "--artifact-cwd=."),
        ("docs", "--append-stable"),
        ("test", "--artifact-cwd=."),
    ] {
        let project = workspace()?;
        let refusal = pm_rust(&project, &[collection, "sample-cli", native_flag, "--json"])?;
        assert_eq!(
            refusal.status.code(),
            Some(3),
            "{}",
            String::from_utf8_lossy(&refusal.stderr)
        );
        let error: serde_json::Value = serde_json::from_slice(&refusal.stderr)?;
        let command = error["recovery"]["attempted_command"]
            .as_str()
            .ok_or("attempted command")?;
        let replay = pm_rust::parse_command_args(command).ok_or("replay arguments")?;
        assert_eq!(
            replay[..5],
            ["pm-rust", "--pm-path", ".", "item", collection]
        );
        seed_item(&project)?;
        let result = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
            .current_dir(project.path())
            .args(&replay[1..])
            .output()?;
        assert!(
            result.status.success(),
            "{command}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let receipt: serde_json::Value = serde_json::from_slice(&result.stdout)?;
        assert_eq!(receipt["id"], "sample-cli");
    }
    Ok(())
}

/// Verifies that the printed retry and its argument vector preserve both scopes.
fn scoped_note_repair_command(
    context: &serde_json::Value,
    mode: &str,
    tracker: &std::path::Path,
    artifact_cwd: &std::path::Path,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    assert_eq!(context["code"], "linked_artifact_note_conflict");
    assert_eq!(
        context["details"]["conflicts"][0]["existing_note"],
        "selected"
    );
    let advice = &context["next_steps"][usize::from(mode == "replace")];
    let command = pm_rust::parse_command_args(advice.as_str().ok_or("repair command")?)
        .ok_or("repair arguments")?;
    assert_eq!(command[..2], ["pm-rust", "--pm-path"]);
    assert_eq!(std::path::Path::new(&command[2]), tracker);
    assert_eq!(command[5], "--artifact-cwd");
    assert_eq!(std::path::Path::new(&command[6]), artifact_cwd);
    let append = context["next_steps"][0].as_str().ok_or("append command")?;
    let append_args = pm_rust::parse_command_args(append).ok_or("append arguments")?;
    assert_eq!(append_args[..7], command[..7]);
    assert_eq!(
        context["recovery"]["suggested_retry_args"],
        serde_json::json!(append_args[1..])
    );
    assert_eq!(context["recovery"]["suggested_retry"], append);
    Ok(command)
}

/// Invokes the CLI with a native-only option and an explicit tracker.
fn native_note_cli_conflict(
    selected: &tempfile::TempDir,
    invocation: &std::path::Path,
    key: &str,
    flag: &str,
    options: &pm_rust::CollectionOptions,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let (cwd, scope) = if flag == "--artifact-cwd=sub" {
        (selected.path(), ".agents/pm")
    } else {
        (invocation, "../.agents/pm")
    };
    let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
        .current_dir(cwd)
        .args([
            "--pm-path",
            scope,
            key,
            "sample-cli",
            flag,
            "--add",
            &options.add[0],
            "--remove",
            &options.remove[0],
            "--note",
            options.note.as_deref().ok_or("note")?,
            "--author=fixture",
            "--json",
        ])
        .output()?;
    assert_eq!(
        output.status.code(),
        Some(4),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let refusal: serde_json::Value = serde_json::from_slice(&output.stderr)?;
    assert!(
        refusal["recovery"]["attempted_command"]
            .as_str()
            .ok_or("attempted command")?
            .starts_with("pm-rust ")
    );
    Ok(refusal)
}

/// A detected session can execute both the refused write and its repair as the same principal.
#[test]
fn detected_session_can_replay_note_repair_under_strict_ownership()
-> Result<(), Box<dyn std::error::Error>> {
    let tracker = workspace()?;
    seed_item(&tracker)?;
    let root = tracker.path().join(".agents/pm");
    let mut settings: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("settings.json"))?)?;
    settings["governance"] = serde_json::json!({"preset":"strict"});
    fs::write(root.join("settings.json"), settings.to_string())?;
    let session = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_pm-rust"))
            .current_dir(tracker.path())
            .env_remove("PM_AUTHOR")
            .env_remove("CLAUDE_CODE")
            .env_remove("CLAUDECODE")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env("CODEX_THREAD_ID", "test-note-session")
            .args(args)
            .output()
    };
    let claim = session(&["claim", "sample-cli", "--json"])?;
    assert!(
        claim.status.success(),
        "{}",
        String::from_utf8_lossy(&claim.stderr)
    );
    let item = pm_rust::Workspace::discover(tracker.path())?.get("sample-cli")?;
    let expected = pm_rust::AuthorIdentity::resolve(
        None,
        None,
        &[("CODEX_THREAD_ID".to_owned(), "test-note-session".to_owned())].into(),
    );
    assert!(expected.instance.is_some());
    assert_eq!(item.metadata.extra["claim_principal"], expected.principal);
    let initial = session(&[
        "files",
        "sample-cli",
        "--add",
        "path=x.rs,note=first",
        "--json",
    ])?;
    assert!(
        initial.status.success(),
        "{}",
        String::from_utf8_lossy(&initial.stderr)
    );
    let out = session(&[
        "files",
        "sample-cli",
        "--add",
        "path=x.rs,note=second",
        "--json",
    ])?;
    let error: serde_json::Value = serde_json::from_slice(&out.stderr)?;
    assert_eq!(error["code"], "linked_artifact_note_conflict");
    let args: Vec<String> =
        serde_json::from_value(error["recovery"]["suggested_retry_args"].clone())?;
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    assert!(
        !args
            .iter()
            .any(|arg| *arg == "--author" || arg.starts_with("--author="))
    );
    let repair = session(&args)?;
    assert!(
        repair.status.success(),
        "{}",
        String::from_utf8_lossy(&repair.stderr)
    );
    let after = session(&["files", "sample-cli", "--json"])?;
    let listed: serde_json::Value = serde_json::from_slice(&after.stdout)?;
    assert_eq!(listed["files"][0]["note"], "first; second");
    Ok(())
}

/// Refusals preserve the selected replay binary after projecting credential-bearing copies.
#[test]
fn projected_collection_recovery_keeps_the_selected_binary()
-> Result<(), Box<dyn std::error::Error>> {
    let project = workspace()?;
    seed_item(&project)?;
    for (scope, binary) in [(&[][..], "pm"), (&["--artifact-cwd", "."][..], "pm-rust")] {
        let mut args = vec!["files", "sample-cli", "--add", "source.rs"];
        args.extend_from_slice(scope);
        args.extend([
            "--author=https://fixture:synthetic-secret%40example.invalid",
            "--message",
            "synthetic-secret public rationale",
            "--json",
        ]);
        let output = pm_rust(&project, &args)?;
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8(output.stderr)?;
        assert!(!stderr.contains("synthetic-secret"));
        let refusal: serde_json::Value = serde_json::from_str(&stderr)?;
        let command = refusal["recovery"]["attempted_command"]
            .as_str()
            .ok_or("command")?;
        let replay = pm_rust::parse_command_args(command).ok_or("replay arguments")?;
        assert_eq!(replay[0], binary);
        assert_eq!(
            replay.iter().any(|arg| arg == "--artifact-cwd"),
            !scope.is_empty()
        );
        assert!(command.contains("public rationale"));
    }
    Ok(())
}

/// Parser refusals redact synthetic URL userinfo in both encodings.
#[test]
fn context_early_path_refusal_preserves_credential_redaction()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    for encoding in [&[][..], &["--json"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
            .current_dir(directory.path())
            .args([
                "context",
                "--token-budget",
                "--path=tracker",
                "--for",
                "https://fixture-name:fixture-value@example.invalid",
            ])
            .args(encoding)
            .output()?;
        assert_eq!(output.status.code(), Some(2));
        let diagnostic = String::from_utf8(output.stderr)?;
        assert!(!diagnostic.contains("fixture-name") && !diagnostic.contains("fixture-value"));
        if encoding.is_empty() {
            assert!(diagnostic.contains("Invalid command usage"));
        } else {
            let receipt: serde_json::Value = serde_json::from_str(&diagnostic)?;
            assert_eq!(receipt["code"], "invalid_command_usage");
            assert_eq!(receipt["refusal"]["surface"], "--token-budget");
        }
    }
    Ok(())
}

/// Both parser and execution refusals preserve context settings warnings and leave the file intact.
#[test]
fn context_refusals_report_stored_settings_warnings() -> Result<(), Box<dyn std::error::Error>> {
    let directory = workspace()?;
    let path = directory.path().join(".agents/pm/settings.json");
    for (stored, warns) in [
        (r#"{"context":{"activity_limit":0}}"#, true),
        (r#"{"context":{"activity_limit":2}}"#, false),
    ] {
        fs::write(&path, stored)?;
        for (flag, value, code) in [
            ("--output-cursor", "invalid", "unsupported_native_option"),
            ("--section", "invalid", "invalid_argument_value"),
        ] {
            for (scope, encoding) in [
                (&[][..], &[][..]),
                (&["--path", "."], &["--json"]),
                (&["--workspace=."], &["--json"]),
            ] {
                let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
                    .current_dir(directory.path())
                    .args(scope)
                    .args(["context", flag, value])
                    .args(encoding)
                    .output()?;
                assert_eq!(output.status.code(), Some(2));
                assert!(output.stdout.is_empty());
                let diagnostic = String::from_utf8(output.stderr)?;
                if encoding.is_empty() {
                    let has_warning = diagnostic
                        .lines()
                        .any(|line| line.starts_with("[pm] warning: settings_read_invalid_schema"));
                    assert_eq!(has_warning, warns, "{diagnostic}");
                } else {
                    let refusal: serde_json::Value = serde_json::from_str(&diagnostic)?;
                    assert_eq!(refusal["code"], code, "{diagnostic}");
                    if warns {
                        assert_eq!(
                            refusal["warnings"],
                            serde_json::json!(["settings_read_invalid_schema"])
                        );
                    } else {
                        assert!(refusal.get("warnings").is_none(), "{diagnostic}");
                    }
                }
            }
        }
        assert_eq!(fs::read_to_string(&path)?, stored);
    }
    Ok(())
}

/// A failed context warning write stops delivery before stdout.
#[cfg(target_os = "linux")]
#[test]
fn context_warning_write_failure_stops_delivery() -> Result<(), Box<dyn std::error::Error>> {
    let directory = workspace()?;
    fs::write(
        directory.path().join(".agents/pm/settings.json"),
        r#"{"context":{"activity_limit":0}}"#,
    )?;
    let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
        .current_dir(directory.path())
        .args(["context", "--for", "handoff"])
        .stderr(fs::OpenOptions::new().write(true).open("/dev/full")?)
        .output()?;
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    Ok(())
}

/// The executable treats an item-shaped scope value as data and retains history refusal reasons.
#[test]
fn orientation_executable_preserves_scope_and_history_diagnostics()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = workspace()?;
    let missing_command = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
        .current_dir(directory.path())
        .args(["--workspace", "item"])
        .output()?;
    assert_eq!(missing_command.status.code(), Some(2));
    assert!(missing_command.stdout.is_empty());
    assert!(String::from_utf8_lossy(&missing_command.stderr).contains("Usage:"));

    seed_item(&directory)?;
    let history = directory.path().join(".agents/pm/history/sample-cli.jsonl");
    let conflicted = "<<<<<<< fixture\n=======\n>>>>>>> fixture\n";
    fs::write(&history, conflicted)?;
    let rejected = pm_rust(&directory, &["history", "sample-cli", "--full"])?;
    assert_eq!(rejected.status.code(), Some(1));
    assert!(rejected.stdout.is_empty());
    let diagnostic = String::from_utf8(rejected.stderr)?;
    assert!(
        diagnostic.contains("Conflict markers break JSONL parsing"),
        "{diagnostic}"
    );
    assert_eq!(fs::read_to_string(history)?, conflicted);
    Ok(())
}

/// A unique inline section gets the published correction and keeps its workspace.
#[test]
fn context_inline_invalid_section_preserves_the_scoped_retry()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = workspace()?;
    let rejected = pm_rust(&directory, &["context", "--section=invalid", "--json"])?;
    assert_eq!(rejected.status.code(), Some(2));
    assert!(rejected.stdout.is_empty());
    let receipt: serde_json::Value = serde_json::from_slice(&rejected.stderr)?;
    assert_eq!(receipt["code"], "invalid_argument_value");
    assert_eq!(receipt["refusal"]["rejected_value"], "invalid");
    assert_eq!(
        receipt["examples"],
        serde_json::json!([
            "pm --pm-path . context --section=hierarchy --json",
            "pm context --help"
        ])
    );
    let example = receipt["examples"][0].as_str().ok_or("retry")?;
    let args = pm_rust::parse_command_args(example).ok_or("retry argv")?;
    let retry = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
        .current_dir(directory.path())
        .env("PM_GLOBAL_PATH", directory.path().join("synthetic-global"))
        .args(&args[1..])
        .output()?;
    assert!(retry.status.success());
    let result: serde_json::Value = serde_json::from_slice(&retry.stdout)?;
    assert_eq!(
        result["sections_included"],
        serde_json::json!(["hierarchy"])
    );
    Ok(())
}

/// Explicit workspace options keep control bytes out of both refusal encodings.
#[test]
fn scoped_orientation_refusals_escape_rejected_controls() -> Result<(), Box<dyn std::error::Error>>
{
    let directory = workspace()?;
    seed_item(&directory)?;
    let scope = directory.path().to_str().ok_or("workspace path")?;
    let rejected = "bad\x1bname\x07with\rcontrols\r\ncontinued";
    for flag in ["--pm-path", "--path"] {
        let attached = format!("{flag}={scope}");
        for prefix in [vec![flag, scope], vec![attached.as_str()]] {
            for invocation in [
                &["context", "--limit", rejected][..],
                &["deps", "sample-cli", "--format", rejected],
                &["item", "deps", "sample-cli", "--format", rejected],
            ] {
                for (shell, expected_text) in [
                    (
                        "posix",
                        concat!(r"bad\x1bname\x07with\rcontrols", "\ncontinued"),
                    ),
                    ("cmd", r"bad\x1bname\x07with controls continued"),
                ] {
                    let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
                        .args(&prefix)
                        .env("PM_COMMAND_SHELL", shell)
                        .args(invocation)
                        .output()?;
                    assert_eq!(output.status.code(), Some(2));
                    assert!(output.stdout.is_empty());
                    let diagnostic = String::from_utf8(output.stderr)?;
                    // proof-behavior
                    assert!(
                        !diagnostic.contains(['\x1b', '\x07', '\r']),
                        "{diagnostic:?}"
                    );
                    let (_, attempted) = diagnostic
                        .split_once("  attempted_command: pm ")
                        .ok_or("attempted command record")?;
                    assert!(attempted.contains(expected_text), "{attempted:?}");
                }
                let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
                    .args(&prefix)
                    .args(invocation)
                    .arg("--json")
                    .output()?;
                assert_eq!(output.status.code(), Some(2));
                assert!(output.stdout.is_empty());
                let diagnostic = String::from_utf8(output.stderr)?;
                let receipt: serde_json::Value = serde_json::from_str(&diagnostic)?;
                assert!(
                    receipt["recovery"]["normalized_args"]
                        .as_array()
                        .is_some_and(|args| args.iter().any(|arg| arg == rejected))
                );
                assert!(diagnostic.contains(r"bad\u001bname\u0007with\rcontrols\r\ncontinued"));
            }
        }
    }
    Ok(())
}

/// A history validation retry cannot be displayed through a control-bearing scope.
#[cfg(unix)]
#[test]
fn scoped_history_validation_withholds_unrenderable_advice()
-> Result<(), Box<dyn std::error::Error>> {
    let parent = tempfile::tempdir()?;
    let fixture = workspace()?;
    seed_item(&fixture)?;
    let scope = "line\nbreak";
    fs::rename(fixture.keep(), parent.path().join(scope))?;
    let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
        .current_dir(parent.path())
        .args([
            "--pm-path",
            scope,
            "history",
            "sample-cli",
            "--strict-exit",
            "--json",
        ])
        .output()?;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let payload: serde_json::Value = serde_json::from_slice(&output.stderr)?;
    assert!(payload["recovery"].get("suggested_retry").is_none());
    assert_eq!(payload["recovery"]["normalized_args"][1], scope);
    Ok(())
}

/// Repeated sections withhold an ambiguous rewrite and address context help.
#[test]
fn repeated_section_recovery_is_addressed_help() -> Result<(), Box<dyn std::error::Error>> {
    let directory = workspace()?;
    for (sections, first) in [
        (
            &["--section", "activity", "--section", "invalid"][..],
            "activity",
        ),
        (
            &["--section", "invalid", "--section", "activity"][..],
            "invalid",
        ),
        (&["--section=invalid", "--section=activity"][..], "invalid"),
    ] {
        let args = ["context"]
            .into_iter()
            .chain(sections.iter().copied())
            .chain(["--json"])
            .collect::<Vec<_>>();
        let failure = pm_rust(&directory, &args)?;
        assert_eq!(failure.status.code(), Some(2));
        let receipt: serde_json::Value = serde_json::from_slice(&failure.stderr)?;
        assert_eq!(receipt["refusal"]["rejected_value"], first);
        assert_eq!(
            receipt["examples"],
            serde_json::json!([
                "pm context --help",
                "pm contracts --command context --flags-only --json"
            ])
        );
    }
    Ok(())
}

/// Context refuses a non-regular manifest without waiting for a writer.
#[cfg(unix)]
#[test]
fn extension_health_fifo_manifest_refuses_promptly() -> Result<(), Box<dyn std::error::Error>> {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let workspace = workspace()?;
    let package = workspace.path().join(".agents/pm/extensions/fixture");
    fs::create_dir_all(&package)?;
    assert!(
        Command::new("mkfifo")
            .arg(package.join("manifest.json"))
            .status()?
            .success()
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
        .current_dir(workspace.path())
        .env("PM_GLOBAL_PATH", workspace.path().join("synthetic-global"))
        .args(["context", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(8);
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Err("context waited for a non-regular manifest".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output()?;
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let receipt: serde_json::Value = serde_json::from_slice(&output.stderr)?;
    assert_eq!(receipt["code"], "unsupported_native_context");
    Ok(())
}

/// Redacting an enrolled credential copied into argv keeps the warning specific to the replay.
#[test]
fn identity_refusal_warns_about_redacted_other_arguments() -> Result<(), Box<dyn std::error::Error>>
{
    let workspace = workspace()?;
    let author = "https://fixture:synthetic-secret@example.invalid";
    for (message, warns) in [("synthetic-secret", true), ("ordinary", false)] {
        let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
            .current_dir(workspace.path())
            .env("PM_AUTHOR", author)
            .args(["claim", "sample-cli", "--message", message, "--json"])
            .output()?;
        assert_eq!(output.status.code(), Some(2));
        let diagnostic = String::from_utf8(output.stderr)?;
        assert!(!diagnostic.contains("synthetic-secret"));
        let receipt: serde_json::Value = serde_json::from_str(&diagnostic)?;
        assert_eq!(
            receipt["next_steps"][0].as_str().is_some_and(|step| {
                step.contains("check the other arguments") && step.contains("PM_AUTHOR")
            }),
            warns
        );
        assert!(
            receipt["recovery"]["normalized_args"]
                .as_array()
                .is_some_and(|args| args
                    .iter()
                    .any(|arg| arg == if warns { "[redacted]" } else { message }))
        );
    }
    Ok(())
}

/// Human search recovery delimits each configured option value for the caller.
#[test]
fn human_recovery_quotes_empty_and_spaced_type_names() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    seed_item(&workspace)?;
    let settings = workspace.path().join(".agents/pm/settings.json");
    for name in ["", "A custom type"] {
        fs::write(
            &settings,
            serde_json::json!({"item_types":{"definitions":[{"name":name}]}}).to_string(),
        )?;
        let output = pm_rust(
            &workspace,
            &["search", "Dispatch", "--type", "missing-type"],
        )?;
        assert_eq!(output.status.code(), Some(2));
        let diagnostic = String::from_utf8(output.stderr)?;
        let rendered = serde_json::json!(name).to_string();
        assert!(
            diagnostic
                .lines()
                .find(|line| line.trim_start().starts_with("allowed_values: "))
                .is_some_and(|line| line.contains(&rendered)),
            "{diagnostic}"
        );
    }
    Ok(())
}

/// The first replayable type produces a successful retry for both option spellings.
#[test]
fn search_recovery_skips_unusable_type_names() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    seed_item(&workspace)?;
    let settings = workspace.path().join(".agents/pm/settings.json");
    for unusable in ["", "a,b"] {
        fs::write(
            &settings,
            serde_json::json!({"item_types":{"definitions":[{"name":unusable},{"name":"B custom type"}]}}).to_string(),
        )?;
        for (spelling, suffix) in [
            (&["--type=missing-type"][..], &["--type=B custom type"][..]),
            (
                &["--type", "missing-type"][..],
                &["--type", "B custom type"][..],
            ),
        ] {
            let mut invocation = vec!["search", "Dispatch", "--json"];
            invocation.extend_from_slice(spelling);
            let failure = pm_rust(&workspace, &invocation)?;
            assert_eq!(failure.status.code(), Some(2));
            let receipt: serde_json::Value = serde_json::from_slice(&failure.stderr)?;
            assert_eq!(receipt["recovery"]["allowed_values"][0], unusable);
            let retry = receipt["examples"][0].as_str().ok_or("retry example")?;
            let argv = pm_rust::parse_recovery_command(retry).ok_or("retry argv")?;
            let argv: Vec<_> = argv[1..].iter().map(String::as_str).collect();
            assert!(argv.ends_with(suffix), "{argv:?}");
            let replay = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
                .current_dir(workspace.path())
                .args(&argv)
                .output()?;
            assert!(
                replay.status.success(),
                "{}",
                String::from_utf8_lossy(&replay.stderr)
            );
        }
    }
    let failure = pm_rust(
        &workspace,
        &[
            "search",
            "Dispatch\nfixture",
            "--type=missing-type",
            "--json",
        ],
    )?;
    assert_eq!(failure.status.code(), Some(2));
    let receipt: serde_json::Value = serde_json::from_slice(&failure.stderr)?;
    assert_eq!(receipt["examples"][0], "pm search --help");
    Ok(())
}

/// `PowerShell` recovery preserves a literal stop marker and the next multiword argv entry.
#[test]
fn powershell_search_recovery_delivers_literal_argv() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    seed_item(&workspace)?;
    let refused = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
        .current_dir(workspace.path())
        .env("PM_COMMAND_SHELL", "powershell")
        .args([
            "search",
            "--type=not-a-type",
            "--json",
            "--",
            "--%",
            "two words",
        ])
        .output()?;
    assert_eq!(refused.status.code(), Some(2));
    let receipt: serde_json::Value = serde_json::from_slice(&refused.stderr)?;
    let example = receipt["examples"][0].as_str().ok_or("retry example")?;
    let arguments = example.strip_prefix("pm ").ok_or("pm invocation")?;
    assert!(
        arguments.ends_with("'--' (,'--%') 'two words'"),
        "{example}"
    );
    // Rendering is always checked. Native argv replay additionally needs Node.
    let node = match Command::new("node").arg("--version").output() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("node unavailable; checked command rendering only");
            return Ok(());
        }
        result => result?,
    };
    assert!(
        node.status.success(),
        "{}",
        String::from_utf8_lossy(&node.stderr)
    );
    fs::write(
        workspace.path().join("argv.cjs"),
        "console.log(JSON.stringify(process.argv.slice(2)))",
    )?;
    fs::write(
        workspace.path().join("read-argv.ps1"),
        format!(
            "$PSNativeCommandArgumentPassing = 'Standard'\n& node argv.cjs {arguments}\n$PSNativeCommandArgumentPassing = 'Legacy'\n& node argv.cjs {arguments}\nexit $LASTEXITCODE\n"
        ),
    )?;
    let shell = Command::new("pwsh")
        .current_dir(workspace.path())
        .args(["-NoLogo", "-NoProfile", "-File", "read-argv.ps1"])
        .output();
    let shell = match shell {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("pwsh unavailable; checked command rendering only");
            return Ok(());
        }
        result => result?,
    };
    assert!(
        shell.status.success(),
        "{}",
        String::from_utf8_lossy(&shell.stderr)
    );
    let replays: Vec<Vec<String>> = String::from_utf8(shell.stdout)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    assert_eq!(replays.len(), 2);
    for argv in &replays {
        assert!(
            argv.ends_with(&["--".to_owned(), "--%".to_owned(), "two words".to_owned()]),
            "{argv:?}"
        );
    }
    assert_eq!(replays[0], replays[1]);
    Ok(())
}

/// Human claim conflicts distinguish unreadable history from an absent activity time.
#[test]
fn human_claim_activity_distinguishes_unavailable_evidence()
-> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    seed_item(&workspace)?;
    expect_ok(&workspace, &["claim", "sample-cli", "--author", "alpha"])?;
    let root = workspace.path().join(".agents/pm");
    let history = root.join("history/sample-cli.jsonl");
    let conflict = || -> Result<String, Box<dyn std::error::Error>> {
        let output = pm_rust(&workspace, &["claim", "sample-cli", "--author", "beta"])?;
        assert_eq!(output.status.code(), Some(4));
        Ok(String::from_utf8(output.stderr)?)
    };
    fs::write(&history, "{malformed}\n")?;
    let unreadable = conflict()?;
    assert!(unreadable.contains("activity unknown"));
    assert!(unreadable.contains("(history unreadable"), "{unreadable}");

    let item = root.join("tasks/sample-cli.toon");
    let document = fs::read_to_string(&item)?;
    let old = document
        .lines()
        .find(|line| line.starts_with("updated_at:"))
        .ok_or("item clock")?;
    fs::write(
        &item,
        document.replacen(old, "updated_at: unknown-clock", 1),
    )?;
    fs::write(
        history,
        serde_json::json!({"op":"claim","ts":"2026-01-02T00:00:00Z",
            "event_class":"maintenance","patch":[{"op":"add","path":"/metadata/assignee","value":"alpha"}]}).to_string(),
    )?;
    let no_clock = conflict()?;
    assert!(no_clock.contains("activity unknown"));
    assert!(no_clock.contains("(no valid activity time)"), "{no_clock}");
    let long_holder = "holder".repeat(29);
    set_legacy_holder(&item, &long_holder)?;
    let long = conflict()?;
    let holder_line = long
        .lines()
        .find(|line| line.starts_with("Held by:"))
        .ok_or("claim-holder line")?;
    assert!(holder_line.starts_with(&format!("Held by: {}...", &long_holder[..120])));
    assert!(!holder_line.contains(&long_holder));
    Ok(())
}

/// Close-ended pause guidance preserves the actor and withholds unsafe scope replay.
#[test]
fn close_ended_pause_guidance_preserves_actor_and_scope() -> Result<(), Box<dyn std::error::Error>>
{
    let workspace = workspace()?;
    seed_item(&workspace)?;
    let prior = "-alpha";
    for args in [
        vec!["claim", "sample-cli", "--author=-alpha", "--json"],
        vec![
            "close",
            "sample-cli",
            "Done",
            "--validate-close",
            "warn",
            "--author=-alpha",
            "--json",
        ],
        vec![
            "claim",
            "sample-cli",
            "--force",
            "--author",
            "beta",
            "--json",
        ],
    ] {
        expect_ok(&workspace, &args)?;
    }
    let item = workspace.path().join(".agents/pm/tasks/sample-cli.toon");
    let before = fs::read(&item)?;
    let check = |scope: &str, author: Option<&str>| -> Result<String, Box<dyn std::error::Error>> {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pm-rust"));
        command
            .current_dir(workspace.path())
            .env("PM_AUTHOR", prior);
        command.args([
            "--pm-path",
            scope,
            "release",
            "sample-cli",
            "--pause",
            "--force",
            "--json",
        ]);
        command.args(author);
        let output = command.output()?;
        assert_eq!(
            output.status.code(),
            Some(4),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let receipt: serde_json::Value = serde_json::from_slice(&output.stderr)?;
        assert_eq!(receipt["code"], "release_claim_ended_by_close");
        assert_eq!(fs::read(&item)?, before);
        Ok(receipt["next_steps"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .find(|step| step.contains("coordinated"))
            .ok_or("takeover guidance")?
            .to_owned())
    };
    let asserted = check(".", Some("--author=-alpha"))?;
    assert!(
        asserted.contains("pm --pm-path . claim sample-cli --force --author=-alpha"),
        "{asserted}"
    );
    let detected = check(".", None)?;
    assert!(
        detected.contains("pm --pm-path . claim sample-cli --force only"),
        "{detected}"
    );
    #[cfg(unix)]
    {
        fs::create_dir(workspace.path().join("https:"))?;
        std::os::unix::fs::symlink(
            workspace.path(),
            workspace
                .path()
                .join("https:/fixture:synthetic-secret@example.invalid"),
        )?;
        let guarded = check("https://fixture:synthetic-secret@example.invalid", None)?;
        assert!(!guarded.contains("synthetic-secret"));
        assert!(
            guarded.contains("pm claim --force as the same author"),
            "{guarded}"
        );
    }
    Ok(())
}

#[path = "support/list_budget_fixture.rs"]
mod list_budget_fixture;

/// CLI delivery keeps the same producer prefix when recharge drops an admitted replay row.
#[test]
fn list_shared_budget_preserves_the_cli_replay_prefix() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = list_budget_fixture::tracker()?;
    let read = |budget: &str, replay: Option<&str>| -> Result<_, Box<dyn std::error::Error>> {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pm-rust"));
        command.current_dir(workspace.path()).args([
            "list",
            "--for",
            "triage",
            "--full",
            "--limit",
            "2",
            "--output-limit",
            "100",
            "--json",
            "--timestamp",
            list_budget_fixture::CLOCK,
            "--output-budget",
            budget,
        ]);
        if let Some(cursor) = replay {
            command.args(["--output-cursor", cursor]);
        }
        let output = command.output()?;
        assert!(
            output.status.success() || output.status.code() == Some(2),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice::<serde_json::Value>(&output.stdout)?)
    };
    let original = read("unbounded", None)?;
    let cursor = list_budget_fixture::replay(&original)?;
    for (budget, replay, expected) in list_budget_fixture::CASES {
        let page = read(&budget.to_string(), replay.then_some(cursor.as_str()))?;
        if let Some(id) = expected {
            assert_eq!(page["items"][0]["id"], id, "{budget} tokens");
            assert!(
                page["read_output"]["estimated_tokens"]
                    .as_u64()
                    .is_some_and(|n| n <= budget as u64)
            );
        } else {
            assert_eq!(
                page["output_budget_exceeded"]["reason"], "requested_budget_infeasible",
                "{budget} tokens"
            );
            assert!(page.get("items").is_none());
        }
    }
    Ok(())
}

/// Cmd records the attempt with folded line endings and withholds such a command as advice.
#[test]
fn close_cmd_records_attempt_and_omits_lossy_retry() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    seed_item(&workspace)?;
    for terminal in [false, true] {
        if terminal {
            expect_ok(
                &workspace,
                &["close", "sample-cli", "First", "--author", "cli-agent"],
            )?;
        }
        let evidence = "first\r\nsecond";
        let args = [
            "--pm-path",
            ".agents/pm",
            "close",
            "sample-cli",
            "Again",
            "--resolution",
            evidence,
            "--validate-close",
            "strict",
            "--author",
            "cli-agent",
        ];
        let run = || {
            let mut command = Command::new(env!("CARGO_BIN_EXE_pm-rust"));
            command
                .current_dir(workspace.path())
                .env("PM_COMMAND_SHELL", "cmd")
                .args(args);
            command
        };
        let output = run().arg("--json").output()?;
        assert_eq!(output.status.code(), Some(if terminal { 4 } else { 2 }));
        let payload: serde_json::Value = serde_json::from_slice(&output.stderr)?;
        let recovery = &payload["recovery"];
        for argv in ["normalized_args", "suggested_retry_args"] {
            assert!(
                recovery[argv]
                    .as_array()
                    .ok_or("argv")?
                    .iter()
                    .any(|arg| arg == evidence)
            );
        }
        assert!(
            recovery["attempted_command"]
                .as_str()
                .ok_or("attempted command")?
                .contains("first second")
        );
        assert!(recovery.get("suggested_retry").is_none());
        let human = String::from_utf8(run().output()?.stderr)?;
        assert!(
            human
                .lines()
                .any(|line| line.contains("attempted_command:") && line.contains("first second"))
        );
        assert!(!human.contains("suggested_retry:") && !human.contains("Run: pm close"));
    }
    #[cfg(unix)]
    {
        let fixtures = tempfile::tempdir()?;
        let selected = self::workspace()?;
        seed_item(&selected)?;
        set_legacy_holder(
            &selected.path().join(".agents/pm/tasks/sample-cli.toon"),
            "legacy-holder",
        )?;
        let scope = "line\nbreak";
        fs::rename(selected.keep(), fixtures.path().join(scope))?;
        let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
            .current_dir(fixtures.path())
            .args([
                "--pm-path",
                scope,
                "close",
                "sample-cli",
                "Done",
                "--author=cli-agent",
                "--json",
            ])
            .output()?;
        assert!(output.status.success(), "{output:?}");
        let receipt: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        assert!(receipt["completion"].get("hint").is_none());
        assert_eq!(
            receipt["released_claim"]["previous_principal"],
            "legacy-holder"
        );
        assert!(receipt["follow_up"].get("suggested_command").is_none());
    }
    Ok(())
}

/// Withhold any close command that would need display escapes, retaining exact JSON argv.
#[test]
fn close_human_escapes_controls_only_for_display() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    seed_item(&workspace)?;
    for terminal in [false, true] {
        if terminal {
            expect_ok(
                &workspace,
                &["close", "sample-cli", "First", "--author", "cli-agent"],
            )?;
        }
        let evidence = "left\x1b[31m\x07\r\nmiddle\tend";
        let args = [
            "close",
            "sample-cli",
            "reason\x08!",
            "--resolution",
            evidence,
            "--validate-close",
            "strict",
            "--author",
            "cli-agent",
        ];
        let run = || {
            let mut command = Command::new(env!("CARGO_BIN_EXE_pm-rust"));
            command
                .current_dir(workspace.path())
                .env("PM_COMMAND_SHELL", "posix")
                .args(args);
            command
        };
        let output = run().output()?;
        assert_eq!(output.status.code(), Some(if terminal { 4 } else { 2 }));
        let text = String::from_utf8(output.stderr)?;
        assert!(!text.chars().any(|ch| ch.is_control() && ch != '\n'));
        assert!(
            text.contains(concat!(r"left\x1b[31m\x07", "\nmiddle end")),
            "{text}"
        );
        assert!(!text.contains("Run: pm close"));
        assert!(text.contains("attempted_command:"));
        assert!(!text.contains("suggested_retry:"));
        assert!(text.contains("--json") && text.contains("recovery.suggested_retry_args"));
        let payload: serde_json::Value =
            serde_json::from_slice(&run().arg("--json").output()?.stderr)?;
        assert!(
            payload["recovery"]["attempted_command"]
                .as_str()
                .ok_or("attempted command")?
                .contains(evidence)
        );
        assert!(payload["recovery"].get("suggested_retry").is_none());
        for key in ["normalized_args", "suggested_retry_args"] {
            assert!(
                payload["recovery"][key]
                    .as_array()
                    .ok_or("argv")?
                    .iter()
                    .any(|arg| arg == evidence)
            );
        }
    }
    let open = self::workspace()?;
    seed_item(&open)?;
    let reason = "--decision\nfirst\rsecond\tthird\x07";
    let output = pm_rust(
        &open,
        &[
            "close",
            "sample-cli",
            "--author=cli-agent",
            "--validate-close",
            "strict",
            "--",
            reason,
        ],
    )?;
    assert_eq!(output.status.code(), Some(2));
    let text = String::from_utf8(output.stderr)?;
    assert!(
        text.contains(
            r"provided_fields: --pm-path, --author, --validate-close, --, --decision\nfirst\rsecond\tthird\x07"
        ),
        "{text}"
    );
    Ok(())
}

/// The published guard forms reach the CLI and stale conflicts retain usable history evidence.
#[test]
fn guarded_update_reports_validation_and_recorded_history() -> Result<(), Box<dyn std::error::Error>>
{
    let workspace = workspace()?;
    seed_item(&workspace)?;
    let history = workspace.path().join(".agents/pm/history/sample-cli.jsonl");
    let stored = fs::read_to_string(&history)?;
    let first: serde_json::Value =
        serde_json::from_str(stored.lines().next().ok_or("create record")?)?;
    let hash = first["after_hash"].as_str().ok_or("created revision")?;
    let mismatched = format!("sample-other={hash}");
    let missing_id = format!("={hash}");
    let non_hex = "g".repeat(64);
    let conflicting = format!("{hash},{}", "0".repeat(64));
    let good = format!("cli={hash}");
    for (guard, code) in [
        ("", "expect_hash_invalid"),
        (&missing_id, "expect_hash_invalid"),
        (&mismatched, "expect_hash_invalid"),
        ("too-short", "expect_hash_invalid"),
        (&non_hex, "expect_hash_invalid"),
        (&conflicting, "expected_revision_duplicate"),
    ] {
        let output = pm_rust(
            &workspace,
            &[
                "update",
                "sample-cli",
                "--title",
                "Rejected",
                "--expect-hash",
                guard,
                "--author=cli-agent",
                "--json",
            ],
        )?;
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        let refusal: serde_json::Value = serde_json::from_slice(&output.stderr)?;
        assert_eq!(refusal["code"], code, "{guard:?}");
        assert_eq!(refusal["refusal"]["surface"], "update");
    }

    let stale = || {
        pm_rust(
            &workspace,
            &[
                "update",
                "sample-cli",
                "--title",
                "Rejected",
                "--expect-hash",
                hash,
                "--author=cli-agent",
                "--json",
            ],
        )
    };
    // A direct edit can advance the document without appending a history row.
    // The creation record is then the last occurrence of the rejected hash.
    let path = workspace.path().join(".agents/pm/tasks/sample-cli.toon");
    let original = fs::read_to_string(&path)?;
    let mut document: serde_json::Value = toon_format::decode_default(&original)?;
    document["title"] = serde_json::json!("External edit");
    fs::write(&path, toon_format::encode_default(&document)?)?;
    let output = stale()?;
    assert_eq!(output.status.code(), Some(4));
    let refused: serde_json::Value = serde_json::from_slice(&output.stderr)?;
    assert_eq!(refused["details"]["expected_revision_recorded"], true);
    assert_eq!(refused["details"]["changes_since"], serde_json::json!([]));
    fs::write(&path, original)?;

    let accepted = pm_rust(
        &workspace,
        &[
            "update",
            "sample-cli",
            "--title",
            "New title",
            "--body",
            "New body",
            "--expect-hash",
            &good,
            "--author=cli-agent",
        ],
    )?;
    assert!(accepted.status.success(), "{accepted:?}");
    assert!(String::from_utf8(accepted.stdout)?.contains("changed_field_count:"));
    add_invalid_recorded_patches(&history)?;
    let conflict: serde_json::Value = serde_json::from_slice(&stale()?.stderr)?;
    assert_eq!(conflict["details"]["expected_revision_recorded"], true);
    let fields = conflict["details"]["changes_since"][0]["fields"]
        .as_array()
        .ok_or("change fields")?;
    assert!(fields.iter().any(|field| field == "title"));
    assert!(fields.iter().any(|field| field == "body"));
    assert!(fields.iter().all(|field| field != "invalid-pointer"));

    fs::write(&history, "{malformed}\n")?;
    let output = stale()?;
    assert_eq!(output.status.code(), Some(4));
    let conflict: serde_json::Value = serde_json::from_slice(&output.stderr)?;
    assert!(conflict.get("details").is_none());
    Ok(())
}

/// Simulates importing a history stream with incomplete or invalid patches.
fn add_invalid_recorded_patches(
    history: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let updated = fs::read_to_string(history)?;
    let mut records: Vec<serde_json::Value> = updated
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let changes = records.last_mut().ok_or("update record")?["patch"]
        .as_array_mut()
        .ok_or("recorded patch")?;
    changes.push(serde_json::json!({"op":"replace","path":"invalid-pointer"}));
    changes.push(serde_json::json!({"op":"replace"}));
    let imported = records
        .iter()
        .map(serde_json::to_string)
        .collect::<Result<Vec<_>, _>>()?
        .join("\n");
    fs::write(history, imported)?;
    Ok(())
}

/// A guarded update of a missing item refuses before attempting journal recovery.
#[test]
fn guarded_update_reports_missing_item() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    let output = pm_rust(
        &workspace,
        &[
            "update",
            "sample-missing",
            "--title",
            "Rejected",
            "--expect-hash",
            &"0".repeat(64),
            "--author=cli-agent",
        ],
    )?;
    assert!(!output.status.success(), "{output:?}");
    assert!(String::from_utf8(output.stderr)?.contains("sample-missing"));
    Ok(())
}

/// A closed receipt stream does not undo a successful guarded update.
#[test]
fn guarded_update_reports_closed_stdout_after_commit() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    seed_item(&workspace)?;
    let selected = pm_rust::Workspace::discover(workspace.path())?;
    let history = fs::read_to_string(selected.pm_root().join("history/sample-cli.jsonl"))?;
    let created: serde_json::Value =
        serde_json::from_str(history.lines().next().ok_or("create record")?)?;
    let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
        .current_dir(workspace.path())
        .args([
            "update",
            "sample-cli",
            "--title",
            "Durable change",
            "--expect-hash",
            created["after_hash"].as_str().ok_or("created revision")?,
            "--author=cli-agent",
        ])
        .stdout(closed_stdout()?)
        .output()?;
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(selected.get("sample-cli")?.metadata.title, "Durable change");
    Ok(())
}

/// A lossy tracker spelling can point to an entirely different item with the same id.
#[cfg(target_os = "linux")]
#[test]
fn revision_conflict_with_non_utf8_scope_withholds_replay() -> Result<(), Box<dyn std::error::Error>>
{
    use std::os::unix::ffi::OsStrExt as _;
    let parent = tempfile::tempdir()?;
    let raw = std::ffi::OsStr::from_bytes(b"selected-\xff");
    for path in [raw, std::ffi::OsStr::new("selected-\u{fffd}")] {
        let fixture = workspace()?;
        seed_item(&fixture)?;
        fs::rename(fixture.keep(), parent.path().join(path))?;
    }
    let alias = std::ffi::OsStr::from_bytes(b"alias-\xff");
    std::os::unix::fs::symlink("selected-\u{fffd}", parent.path().join(alias))?;
    for (scope, json) in [(raw, true), (raw, false), (alias, true)] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pm-rust"));
        command
            .current_dir(parent.path())
            .arg("--pm-path")
            .arg(scope)
            .args([
                "update",
                "sample-cli",
                "--title",
                "Rejected",
                "--author=cli-agent",
                "--expect-hash",
                &"0".repeat(64),
            ]);
        if json {
            command.arg("--json");
        }
        let output = command.output()?;
        assert_eq!(output.status.code(), Some(4));
        let text = String::from_utf8(output.stderr)?;
        assert!(!text.contains('\u{fffd}'), "{text}");
        assert!(
            text.contains("tracker path needed by this recovery cannot be encoded as UTF-8"),
            "{text}"
        );
        assert!(text.contains("--fields item_hash"), "{text}");
        assert!(!text.contains("pm get") && !text.contains("pm --pm-path"));
        if json {
            let receipt: serde_json::Value = serde_json::from_str(&text)?;
            assert_eq!(receipt["code"], "item_revision_conflict");
            assert!(receipt["current_revision"].is_string());
            assert_eq!(receipt["recovery"]["provided_fields"][0], "--title");
            assert!(receipt["recovery"].get("attempted_command").is_none());
            assert!(receipt["recovery"].get("normalized_args").is_none());
        }
    }
    Ok(())
}

/// Success and both types of refusal must not synthesize lossy close commands either.
#[cfg(any(target_os = "linux", windows))]
#[test]
fn close_with_non_utf8_scope_withholds_replay() -> Result<(), Box<dyn std::error::Error>> {
    let parent = tempfile::tempdir()?;
    let fixture = workspace()?;
    seed_item(&fixture)?;
    let raw = test_native_path::non_utf8_component();
    fs::rename(fixture.keep(), parent.path().join(&raw))?;
    for (mode, exit) in [("strict", 2), ("warn", 0), ("warn", 4)] {
        let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
            .current_dir(parent.path())
            .arg("--pm-path")
            .arg(&raw)
            .args([
                "close",
                "sample-cli",
                "Reason",
                "--author=cli-agent",
                "--validate-close",
                mode,
                "--json",
            ])
            .output()?;
        assert_eq!(output.status.code(), Some(exit));
        let receipt: serde_json::Value = serde_json::from_slice(if exit == 0 {
            &output.stdout
        } else {
            &output.stderr
        })?;
        assert!(!receipt.to_string().contains('\u{fffd}'), "{receipt}");
        let outcome = if exit == 0 { "follow_up" } else { "recovery" };
        assert_eq!(receipt[outcome]["missing"][0], "--resolution");
        assert!(receipt["completion"].get("hint").is_none());
        assert!(receipt["follow_up"].get("suggested_command_args").is_none());
        assert!(receipt["recovery"].get("suggested_retry_args").is_none());
    }
    Ok(())
}

/// Only the incoming note is needed for either repair, even with a private stored note.
#[test]
fn clean_note_retry_replays_after_cli_redaction() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace()?;
    seed_item(&workspace)?;
    expect_ok(
        &workspace,
        &[
            "files",
            "sample-cli",
            "--add",
            "path=source.rs,note=https://stored:synthetic-marker@example.invalid",
            "--author=fixture",
        ],
    )?;
    for incoming in ["first\nsecond", "public"] {
        let output = pm_rust(
            &workspace,
            &[
                "files",
                "sample-cli",
                "--add",
                "source.rs",
                "--note",
                incoming,
                "--author=fixture",
                "--json",
            ],
        )?;
        assert_eq!(output.status.code(), Some(4));
        let receipt: serde_json::Value = serde_json::from_slice(&output.stderr)?;
        assert!(!receipt.to_string().contains("synthetic-marker"));
        let args: Vec<String> =
            serde_json::from_value(receipt["recovery"]["suggested_retry_args"].clone())?;
        assert!(args.contains(&incoming.to_owned()));
        let steps = receipt["next_steps"].as_array().ok_or("steps")?;
        assert!(!steps.iter().any(|step| step == pm_rust::refusal::RESTORE));
        if incoming.contains('\n') {
            assert!(receipt["recovery"].get("suggested_retry").is_none());
            assert!(
                steps
                    .iter()
                    .all(|step| !step.as_str().unwrap_or_default().starts_with("pm "))
            );
        } else {
            let commands: Vec<_> = steps
                .iter()
                .filter_map(|step| step.as_str().filter(|s| s.starts_with("pm ")))
                .collect();
            assert_eq!(commands.len(), 2);
            assert_eq!(receipt["recovery"]["suggested_retry"], commands[0]);
            assert!(commands[1].contains("--note-conflict replace"));
            let replay = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
                .current_dir(workspace.path())
                .args(&args)
                .output()?;
            assert!(
                replay.status.success(),
                "{}",
                String::from_utf8_lossy(&replay.stderr)
            );
        }
    }
    Ok(())
}

/// Contention keeps exact controls in argv and withholds credential-bearing retries.
#[test]
fn update_lock_preserves_safe_recovery_for_controls_and_credentials()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = workspace()?;
    seed_item(&fixture)?;
    let gate = fs::File::options().read(true).write(true).open(
        fixture
            .path()
            .join(".agents/pm/locks/sample-cli.lock.gate-lease"),
    )?;
    gate.try_lock()?;
    for (title, exact) in [
        ("line one\nline two", true),
        ("https://fixture:synthetic-token@example.invalid", false),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
            .current_dir(fixture.path())
            .env("PM_LOCK_WAIT_MS", "0")
            .args([
                "update",
                "sample-cli",
                "--title",
                title,
                "--author=cli-agent",
                "--json",
            ])
            .output()?;
        assert_eq!(output.status.code(), Some(4), "{output:?}");
        let receipt: serde_json::Value = serde_json::from_slice(&output.stderr)?;
        assert_eq!(receipt["code"], "lock_conflict");
        assert!(receipt["recovery"].get("suggested_retry").is_none());
        assert_eq!(
            receipt["recovery"]["suggested_retry_args"]
                .as_array()
                .is_some_and(|args| args.iter().any(|arg| arg == title)),
            exact
        );
        assert!(receipt["next_steps"][0].is_string());
    }
    Ok(())
}

/// Retry examples must follow the same tracker and omission rules as the argument bundle.
#[cfg(target_os = "linux")]
#[test]
fn update_lock_recovery_never_offers_a_different_tracker() -> Result<(), Box<dyn std::error::Error>>
{
    use std::os::unix::ffi::OsStrExt as _;
    let parent = tempfile::tempdir()?;
    for bytes in [b"scope-\xff".as_slice(), b"scope-\n"] {
        let path = std::ffi::OsStr::from_bytes(bytes);
        let fixture = workspace()?;
        seed_item(&fixture)?;
        let selected = parent.path().join(path);
        fs::rename(fixture.keep(), &selected)?;
        let gate = fs::File::options()
            .read(true)
            .write(true)
            .open(selected.join(".agents/pm/locks/sample-cli.lock.gate-lease"))?;
        gate.try_lock()?;
        let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
            .current_dir(parent.path())
            .env("PM_LOCK_WAIT_MS", "0")
            .arg("--pm-path")
            .arg(path)
            .args([
                "update",
                "sample-cli",
                "--title",
                "Retry",
                "--json",
                "--author=cli-agent",
            ])
            .output()?;
        assert_eq!(output.status.code(), Some(4));
        let receipt: serde_json::Value = serde_json::from_slice(&output.stderr)?;
        assert_eq!(receipt["code"], "lock_conflict");
        assert!(!receipt.to_string().contains('\u{fffd}'));
        assert!(receipt["examples"].as_array().is_none_or(Vec::is_empty));
        assert!(receipt["recovery"].get("suggested_retry").is_none());
        assert_eq!(
            receipt["recovery"]["suggested_retry_args"][1].as_str(),
            path.to_str()
        );
    }
    Ok(())
}

/// Covers recovery advice across the CLI's actual tracker and output boundaries.
#[test]
fn withheld_recovery_keeps_usable_guidance() -> Result<(), Box<dyn std::error::Error>> {
    use std::ffi::OsStr;

    let probe = tempfile::tempdir()?;
    let scopes = [
        OsStr::new("ordinary"),
        #[cfg(not(windows))]
        OsStr::new("line\nbreak"),
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt as _;
            OsStr::from_bytes(b"non-utf8-\xff")
        },
    ];

    let mut failures = Vec::new();
    for scope in scopes {
        match fs::create_dir(probe.path().join(scope)) {
            Ok(()) => {}
            // macOS filesystems can reject names that cannot be represented as UTF-8.
            // The refusal scope is also exercised in memory on Unix and Windows.
            Err(_) if cfg!(target_os = "macos") && scope.to_str().is_none() => continue,
            Err(error) => return Err(error.into()),
        }
        for case in WITHHELD_RECOVERY_CASES {
            for json in [false, true] {
                let modes = if scope.to_str().is_none() {
                    &[None, Some(""), Some("nested")][..]
                } else {
                    &[None][..]
                };
                for &directory in modes {
                    if let Err(error) = check_withheld_recovery(scope, case, json, directory) {
                        failures.push(format!(
                            "{} {scope:?} dir={directory:?} json={json}: {error}",
                            case.name
                        ));
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

/// Renaming recovers commands without changing relative operands or the target item.
#[cfg(target_os = "linux")]
#[test]
fn scope_loss_recovery_resolves_same_tracker() -> Result<(), Box<dyn std::error::Error>> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};

    let fixture = workspace()?;
    seed_item(&fixture)?;
    fs::create_dir(fixture.path().join("nested"))?;
    let run = |project: &std::path::Path, args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_pm-rust"))
            .current_dir(project.join("nested"))
            .env("PM_COMMAND_SHELL", "posix")
            .args(args)
            .args(["--author=cli-agent", "--json"])
            .output()
    };
    let files = ["files", "sample-cli", "--add", "path=source.rs,note=second"];
    let added = run(
        fixture.path(),
        &["files", "sample-cli", "--add", "path=source.rs,note=first"],
    )?;
    assert!(added.status.success(), "{added:?}");
    let closed = run(
        fixture.path(),
        &["close", "sample-cli", "--validate-close", "off", "Done"],
    )?;
    assert!(closed.status.success(), "{closed:?}");
    let parent = tempfile::tempdir()?;
    let project = parent.path().join(OsStr::from_bytes(b"selected-\xff"));
    let renamed = parent.path().join("selected");
    fs::rename(fixture.keep(), &project)?;

    let attempts = [
        (&files[..], "linked_artifact_note_conflict"),
        (
            &["close", "sample-cli", "Again"][..],
            "terminal_state_conflict",
        ),
    ];
    let mut before = Vec::new();
    for (args, code) in attempts {
        let output = run(&project, args)?;
        assert_eq!(output.status.code(), Some(4), "{output:?}");
        let text = String::from_utf8(output.stderr)?;
        let receipt: serde_json::Value = serde_json::from_str(&text)?;
        assert_eq!(receipt["code"], code, "{text}");
        before.push((receipt, text));
    }
    fs::rename(&project, &renamed)?;
    for ((args, _), (refused, text)) in attempts.into_iter().zip(before) {
        let output = run(&renamed, args)?;
        assert_eq!(output.status.code(), Some(4), "{output:?}");
        let recovered: serde_json::Value = serde_json::from_slice(&output.stderr)?;
        assert_eq!(recovered["code"], refused["code"]);
        assert_eq!(
            recovered["recovery"]["missing"],
            refused["recovery"]["missing"]
        );
        assert!(
            refused["recovery"].get("suggested_retry_args").is_none(),
            "{text}"
        );
        assert!(
            text.contains("Give the affected directory a UTF-8 name"),
            "{text}"
        );
        assert!(
            !text.contains("project directory") && !text.contains("symlink"),
            "{text}"
        );
        let argv = recovered["recovery"]["suggested_retry_args"]
            .as_array()
            .ok_or("retry argv after rename")?;
        if args[0] == "files" {
            assert!(argv.iter().any(|arg| arg == "path=source.rs,note=second"));
            assert_eq!(
                recovered["details"]["conflicts"][0]["path"],
                "nested/source.rs"
            );
            assert_eq!(recovered["details"], refused["details"]);
        } else {
            assert!(argv.iter().any(|arg| arg == "--expect-hash"));
        }
    }
    Ok(())
}

/// An exact explicit alias can still scope recovery to a non-UTF-8 tracker.
#[cfg(target_os = "linux")]
#[test]
fn explicit_utf8_alias_preserves_recovery_scope() -> Result<(), Box<dyn std::error::Error>> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};
    let fixture = workspace()?;
    seed_item(&fixture)?;
    expect_ok(
        &fixture,
        &[
            "files",
            "sample-cli",
            "--add",
            "path=source.rs,note=first",
            "--author=cli-agent",
        ],
    )?;
    let parent = tempfile::tempdir()?;
    let project = parent.path().join(OsStr::from_bytes(b"selected-\xff"));
    fs::rename(fixture.keep(), &project)?;
    let files = ["files", "sample-cli", "--add", "path=source.rs,note=second"];
    let alias = parent.path().join("tracker-alias");
    std::os::unix::fs::symlink(&project, &alias)?;
    let alias_path = alias.to_str().ok_or("UTF-8 alias")?;
    let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
        .current_dir(parent.path())
        .env("PM_COMMAND_SHELL", "posix")
        .args(["--pm-path", alias_path])
        .args(files)
        .args(["--author=cli-agent", "--json"])
        .output()?;
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    let alias_refusal: serde_json::Value = serde_json::from_slice(&output.stderr)?;
    assert_eq!(
        alias_refusal["recovery"]["suggested_retry_args"][1], alias_path,
        "{alias_refusal}"
    );
    assert!(!String::from_utf8(output.stderr)?.contains('\u{fffd}'));
    let output = Command::new(env!("CARGO_BIN_EXE_pm-rust"))
        .current_dir(parent.path())
        .arg(format!("--pm-path={alias_path}"))
        .args(["assurance", "show", "gate", "missing", "--json"])
        .output()?;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let text = String::from_utf8(output.stderr)?;
    assert!(!text.contains('\u{fffd}'));
    let assurance: serde_json::Value = serde_json::from_str(&text)?;
    assert_eq!(assurance["recovery"]["normalized_args"][1], alias_path);
    assert!(assurance["recovery"].get("next_best_command").is_none());
    assert_eq!(
        assurance["next_steps"][0],
        pm_rust::refusal::SCOPE_LOSS_STEP
    );
    Ok(())
}

struct WithheldRecoveryCase {
    name: &'static str,
    code: &'static str,
    exit: i32,
    args: &'static [&'static str],
    manual: &'static [&'static str],
    has_retry: bool,
}

const WITHHELD_RECOVERY_CASES: &[WithheldRecoveryCase] = &[
    WithheldRecoveryCase {
        name: "revision conflict",
        code: "item_revision_conflict",
        exit: 4,
        args: &[
            "update",
            "sample-cli",
            "--title",
            "Changed",
            "--expect-hash",
            "0000000000000000000000000000000000000000000000000000000000000000",
        ],
        manual: &["get", "--fields item_hash", "update", "--expect-hash"],
        has_retry: false,
    },
    WithheldRecoveryCase {
        name: "note conflict",
        code: "linked_artifact_note_conflict",
        exit: 4,
        args: &["files", "sample-cli", "--add", "path=source.rs,note=second"],
        manual: &["files", "--add", "--note-conflict"],
        has_retry: true,
    },
    WithheldRecoveryCase {
        name: "close evidence",
        code: "close_validation_missing_fields",
        exit: 2,
        args: &[
            "close",
            "sample-cli",
            "--validate-close",
            "strict",
            "Reason",
        ],
        manual: &[
            "close",
            "--resolution",
            "--expected-result",
            "--actual-result",
        ],
        has_retry: true,
    },
    WithheldRecoveryCase {
        name: "delimited close evidence",
        code: "close_validation_missing_fields",
        exit: 2,
        args: &[
            "close",
            "sample-cli",
            "--validate-close",
            "strict",
            "--",
            "--resolution",
        ],
        manual: &[
            "close",
            "--resolution",
            "--expected-result",
            "--actual-result",
        ],
        has_retry: false,
    },
    WithheldRecoveryCase {
        name: "repeat close",
        code: "terminal_state_conflict",
        exit: 4,
        args: &["close", "sample-cli", "Again"],
        manual: &[
            "update",
            "--resolution",
            "--expected-result",
            "--actual-result",
            "--expect-hash",
        ],
        has_retry: true,
    },
    WithheldRecoveryCase {
        name: "release after close",
        code: "release_claim_ended_by_close",
        exit: 4,
        args: &["release", "sample-cli", "--pause", "--force"],
        manual: &["claim", "--force"],
        has_retry: false,
    },
    WithheldRecoveryCase {
        name: "duplicate target",
        code: "duplicate_target_missing",
        exit: 2,
        args: &["close", "sample-cli", "--duplicate-of", "sample-missing"],
        manual: &["close", "--duplicate-of"],
        has_retry: false,
    },
    WithheldRecoveryCase {
        name: "duplicate target already duplicate",
        code: "duplicate_target_is_duplicate",
        exit: 2,
        args: &["close", "sample-cli", "--duplicate-of", "sample-duplicate"],
        manual: &[],
        has_retry: false,
    },
    WithheldRecoveryCase {
        name: "lock conflict",
        code: "lock_conflict",
        exit: 4,
        args: &["update", "sample-cli", "--title", "Retry"],
        manual: &["update", "--title"],
        has_retry: true,
    },
    WithheldRecoveryCase {
        name: "token budget",
        code: "invalid_argument_value",
        exit: 2,
        args: &[
            "deps",
            "sample-cli",
            "--format",
            "context",
            "--token-budget",
            "100",
        ],
        manual: &[],
        has_retry: false,
    },
    WithheldRecoveryCase {
        name: "token budget with no verified retry",
        code: "invalid_argument_value",
        exit: 2,
        args: &[
            "deps",
            "sample-cli",
            "--format",
            "context",
            "--token-budget",
            "100",
        ],
        manual: &[],
        has_retry: false,
    },
    WithheldRecoveryCase {
        name: "invalid identity",
        code: "invalid_argument_value",
        exit: 2,
        args: &[
            "update",
            "sample-cli",
            "--title",
            "Refused",
            "--author=https://fixture:synthetic-token@example.invalid",
        ],
        manual: &[],
        has_retry: false,
    },
    WithheldRecoveryCase {
        name: "assurance discovery",
        code: "invalid_argument_value",
        exit: 2,
        args: &["assurance", "show", "gate", "sample-missing"],
        manual: &[],
        has_retry: false,
    },
    WithheldRecoveryCase {
        name: "direction with terminal controls",
        code: "invalid_argument_value",
        exit: 2,
        args: &[
            "deps",
            "sample-cli",
            "--format",
            "context",
            "--direction",
            "out\x1bgoing\x07",
        ],
        manual: &[],
        has_retry: false,
    },
    WithheldRecoveryCase {
        name: "rejected packet cursor",
        code: "invalid_query_cursor",
        exit: 2,
        args: &[
            "deps",
            "sample-cli",
            "--format",
            "context",
            "--cursor",
            "invalid-cursor",
        ],
        manual: &[],
        has_retry: false,
    },
    WithheldRecoveryCase {
        name: "rejected cursor",
        code: "invalid_query_cursor",
        exit: 2,
        args: &["list", "--after", "invalid-cursor"],
        manual: &[],
        has_retry: false,
    },
    WithheldRecoveryCase {
        name: "repeat close with full evidence",
        code: "terminal_state_conflict",
        exit: 4,
        args: &["close", "sample-cli", "Again"],
        manual: &[],
        has_retry: false,
    },
    #[cfg(target_os = "linux")]
    WithheldRecoveryCase {
        name: "close committed before stale release lock",
        code: "stale_lock_requires_override",
        exit: 4,
        args: &[
            "close",
            "sample-cli",
            "Done",
            "--validate-close",
            "off",
            "--release-assignment",
        ],
        manual: &[],
        has_retry: false,
    },
    #[cfg(target_os = "linux")]
    WithheldRecoveryCase {
        name: "close committed before busy release lock",
        code: "lock_conflict",
        exit: 4,
        args: &[
            "close",
            "sample-cli",
            "Done",
            "--validate-close",
            "off",
            "--release-assignment",
        ],
        manual: &[],
        has_retry: false,
    },
    #[cfg(target_os = "linux")]
    WithheldRecoveryCase {
        name: "pause updated before release lock",
        code: "lock_conflict",
        exit: 4,
        args: &["release", "sample-cli", "--pause", "--force"],
        manual: &[],
        has_retry: false,
    },
    #[cfg(target_os = "linux")]
    WithheldRecoveryCase {
        name: "claim committed before status lock",
        code: "lock_conflict",
        exit: 4,
        args: &["start-task", "sample-cli", "--force"],
        manual: &[],
        has_retry: false,
    },
];

fn check_withheld_recovery(
    scope: &std::ffi::OsStr,
    case: &WithheldRecoveryCase,
    json: bool,
    directory: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    let output = run_scoped_refusal(scope, case, json, directory)?;
    let text = String::from_utf8(output.stderr)?;
    if output.status.code() != Some(case.exit) || !output.stdout.is_empty() {
        return Err(format!("unexpected status {}: {text}", output.status).into());
    }
    if text.contains("scope_bound_step_offsets") {
        return Err(format!("internal producer field in {}: {text}", case.name).into());
    }
    let structured = json
        || matches!(
            case.name,
            "lock conflict"
                | "duplicate target"
                | "duplicate target already duplicate"
                | "close committed before stale release lock"
                | "close committed before busy release lock"
        );
    let receipt: serde_json::Value = if structured {
        serde_json::from_str(&text)?
    } else {
        if !text.starts_with("Error: ") {
            return Err("expected readable refusal".into());
        }
        serde_json::Value::Null
    };
    if structured && receipt["code"] != case.code {
        return Err(format!("wrong refusal code: {text}").into());
    }

    if scope == "ordinary"
        || matches!(
            case.name,
            "repeat close with full evidence" | "assurance discovery"
        ) && scope.to_str().is_some()
    {
        return Ok(());
    }
    let steps = if structured {
        receipt["next_steps"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        text.split_once("Next steps:\n")
            .map_or("", |(_, steps)| {
                steps.split("\n\n").next().unwrap_or_default()
            })
            .to_owned()
    };
    if steps.is_empty() || text.contains('\u{fffd}') {
        return Err(format!("missing usable next steps: {text}").into());
    }
    for field in [
        "next_best_command",
        "suggested_retry",
        "suggested_retry_args",
        "normalized_args",
    ] {
        let reference = format!("recovery.{field}");
        let names_field = text
            .match_indices(&reference)
            .any(|(index, _)| !text[index + reference.len()..].starts_with('_'));
        if names_field
            && (structured && receipt["recovery"].get(field).is_none()
                || !structured && matches!(field, "next_best_command" | "suggested_retry"))
        {
            return Err(format!("dangling {reference}: {text}").into());
        }
    }
    if scope.to_str().is_none() {
        check_unscoped_facts(case, &receipt, &steps, &text)?;
        if json {
            check_unscoped_producer_facts(case, &receipt, &text)?;
        }
        return Ok(());
    }
    if case.manual.is_empty() {
        return Ok(());
    }
    if case.has_retry
        && let Some(scope) = scope.to_str()
    {
        if structured {
            let args = receipt["recovery"]["suggested_retry_args"]
                .as_array()
                .ok_or("missing retry argv")?;
            if !args.iter().any(|arg| arg == scope) {
                return Err(format!("retry lost tracker scope: {text}").into());
            }
        } else if !text.contains("recovery.suggested_retry_args") {
            return Err(format!("missing exact argv guidance: {text}").into());
        }
    } else if !steps.lines().any(|step| {
        step.contains("the same tracker") && case.manual.iter().all(|word| step.contains(word))
    }) {
        return Err(format!("missing manual repair: {text}").into());
    }
    Ok(())
}

/// Compares path-independent facts with the same producer on an ordinary path.
fn check_unscoped_producer_facts(
    case: &WithheldRecoveryCase,
    receipt: &serde_json::Value,
    text: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let ordinary = run_scoped_refusal(std::ffi::OsStr::new("ordinary"), case, true, None)?;
    let baseline: serde_json::Value = serde_json::from_slice(&ordinary.stderr)?;
    for field in ["required", "why", "claimed_by"] {
        // The revision producer already omits its inline command for a raw path.
        let expected = if field == "required" && case.code == "item_revision_conflict" {
            serde_json::json!(
                "Re-read sample-cli, decide again against the current revision, then retry with --expect-hash <item_hash>."
            )
        } else {
            baseline[field].clone()
        };
        if receipt[field] != expected
            && !(field == "required" && case.name == "assurance discovery")
        {
            return Err(format!("changed producer fact {field}: {text}").into());
        }
    }
    for field in [
        "missing",
        "token_budget",
        "completed_step",
        "retry_after_ms",
    ] {
        if receipt["recovery"][field] != baseline["recovery"][field] {
            return Err(format!("changed recovery fact {field}: {text}").into());
        }
    }
    Ok(())
}

fn check_unscoped_facts(
    case: &WithheldRecoveryCase,
    receipt: &serde_json::Value,
    steps: &str,
    text: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let recovery = &receipt["recovery"];
    let scope_help = "The tracker path needed by this recovery cannot be encoded as UTF-8.";
    if steps.contains("Add --dry-run to preview cleanup.") {
        return Err(format!("detached cleanup preview: {text}").into());
    }
    if steps.matches(scope_help).count() != 1
        || !steps.contains("Give the affected directory a UTF-8 name")
        || steps.contains("without the tracker option")
        || steps.contains("UTF-8 path or symlink")
    {
        return Err(format!("missing or duplicated scope recovery: {text}").into());
    }
    let keeps_evidence = match case.name {
        "close evidence" | "delimited close evidence" => {
            steps.contains(
                "Use --validate-close warn only when governance permits an evidenced exception.",
            ) && case.manual.iter().all(|word| text.contains(word))
                && (receipt.is_null() || recovery["missing"].is_array())
        }
        "release after close" => {
            steps.contains("Ask other-agent to release or hand off sample-cli.")
                && text.contains("other-agent")
        }
        "token budget" if receipt.is_null() => {
            text.contains("requested_token_budget: 100")
                && text.contains("feasible_token_budget:")
                && text.contains(
                    "relationship_summary (Inspect bounded counts separately from context rows.)",
                )
        }
        "token budget" => {
            recovery["token_budget"]["requested_tokens"] == 100
                && recovery["token_budget"]["feasible_tokens"].is_u64()
                && recovery["fallback_candidates"][0]["source"] == "relationship_summary"
                && recovery["fallback_candidates"][0]["reason"].is_string()
                && recovery["fallback_candidates"][0].get("command").is_none()
        }
        "token budget with no verified retry" if receipt.is_null() => {
            text.contains("requested_token_budget: 100")
                && text.contains("feasible_token_budget: unavailable")
        }
        "token budget with no verified retry" => {
            recovery["token_budget"]["requested_tokens"] == 100
                && recovery["token_budget"]["feasible_tokens"].is_null()
        }
        "close committed before busy release lock"
        | "close committed before stale release lock" => {
            steps.contains("The close step already completed. Continue with the failed step only.")
                && !steps.contains("Repeat close")
        }
        "invalid identity" => steps.contains("Rerun with --author set to a plain name."),
        "rejected packet cursor" => {
            steps
                .matches("Repeat the original query without --cursor")
                .count()
                == 1
                && !steps.contains("DepsOptions::cursor")
        }
        "assurance discovery" => {
            text.contains("assurance list gate") && text.contains("output budget")
        }
        "rejected cursor" => {
            steps.contains("Repeat the original query without --after to obtain a fresh cursor.")
        }
        "pause updated before release lock" => {
            steps.contains("The update step already completed. Continue with the failed step only.")
                && (receipt.is_null() || recovery["completed_step"] == "update")
        }
        "claim committed before status lock" => {
            steps.contains("The claim step already completed. Continue with the failed step only.")
                && steps.contains("Inspect the persisted state before retrying the failed step.")
                && (receipt.is_null()
                    || recovery["completed_step"] == "claim" && recovery["retry_after_ms"] == 250)
        }
        _ => text.contains("What is required:") || receipt["required"].is_string(),
    };
    if case.name == "direction with terminal controls"
        && (text.contains(['\x1b', '\x07'])
            || receipt.is_null() && (!text.contains(r"\x1b") || !text.contains(r"\x07")))
    {
        return Err(format!("unescaped orientation controls: {text:?}").into());
    }
    if !keeps_evidence
        || unscoped_advice_contains_command(receipt, steps, text)
        || recovery.get("normalized_args").is_some()
        || recovery.get("suggested_command").is_some()
        || text.contains("attempted_command:")
        || text.contains("pm get sample-cli")
        || recovery.get("suggested_retry").is_some()
        || recovery.get("suggested_retry_args").is_some()
        || recovery.get("next_best_command").is_some()
        || recovery.get("attempted_command").is_some()
    {
        return Err(format!("lost producer facts or retained an unsafe command: {text}").into());
    }
    Ok(())
}

/// Recognizes commands in advice, independently of prose in required and why.
fn unscoped_advice_contains_command(receipt: &serde_json::Value, steps: &str, text: &str) -> bool {
    let examples = text.split_once("\nExamples:\n").map_or("", |(_, section)| {
        section.split("\n\n").next().unwrap_or_default()
    });
    let advice = format!(
        "{steps}\n{examples}\n{}\n{}",
        receipt["examples"], receipt["recovery"]
    );
    [
        "close", "claim", "release", "update", "get", "history", "list", "search", "files", "docs",
        "deps", "gc", "--help",
    ]
    .iter()
    .any(|verb| {
        advice.contains(&format!("pm {verb}")) || advice.contains(&format!("pm-rust {verb}"))
    })
}

fn run_scoped_refusal(
    scope: &std::ffi::OsStr,
    case: &WithheldRecoveryCase,
    json: bool,
    directory: Option<&str>,
) -> Result<std::process::Output, Box<dyn std::error::Error>> {
    let parent = tempfile::tempdir()?;
    let fixture = workspace()?;
    seed_item(&fixture)?;
    prepare_recovery_fixture(&fixture, case.name, directory)?;
    let selected = parent.path().join(scope);
    fs::rename(fixture.keep(), &selected)?;
    let _gate = if case.name == "lock conflict" {
        let gate = fs::File::options()
            .read(true)
            .write(true)
            .open(selected.join(".agents/pm/locks/sample-cli.lock.gate-lease"))?;
        gate.try_lock()?;
        Some(gate)
    } else {
        None
    };
    let mut command = Command::new(env!("CARGO_BIN_EXE_pm-rust"));
    command
        .env("PM_COMMAND_SHELL", "posix")
        .env("PM_LOCK_WAIT_MS", "0");
    if let Some(directory) = directory {
        let cwd = selected.join(directory);
        fs::create_dir_all(&cwd)?;
        command.current_dir(cwd);
    } else {
        command
            .current_dir(parent.path())
            .arg("--pm-path")
            .arg(scope);
    }
    command.arg(case.args[0]);
    if !matches!(case.args[0], "deps" | "list" | "assurance") && case.name != "invalid identity" {
        command.arg("--author=cli-agent");
    }
    if json {
        command.arg("--json");
    }
    command.args(&case.args[1..]);
    #[cfg(target_os = "linux")]
    {
        let root = selected.join(".agents/pm");
        match case.name {
            "close committed before stale release lock" => {
                return interpose_close_release(&mut command, &root, true);
            }
            "close committed before busy release lock" => {
                return interpose_close_release(&mut command, &root, false);
            }
            "pause updated before release lock" => {
                return interpose_pause_release(&mut command, &root);
            }
            "claim committed before status lock" => {
                return interpose_claim_status(&mut command, &root);
            }
            _ => {}
        }
    }
    Ok(command.output()?)
}

/// Installs the preconditions for the requested refusal in the selected fixture.
fn prepare_recovery_fixture(
    fixture: &TempDir,
    case: &str,
    directory: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    match case {
        "pause updated before release lock" => expect_ok(
            fixture,
            &["claim", "sample-cli", "--start", "--author=cli-agent"],
        )?,
        "duplicate target already duplicate" => {
            for id in ["sample-canonical", "sample-duplicate"] {
                expect_ok(
                    fixture,
                    &[
                        "create",
                        "--id",
                        id,
                        "--title",
                        id,
                        "--type",
                        "Task",
                        "--author=cli-agent",
                    ],
                )?;
            }
            expect_ok(
                fixture,
                &[
                    "close",
                    "sample-duplicate",
                    "--duplicate-of",
                    "sample-canonical",
                    "--author=cli-agent",
                ],
            )?;
        }
        "note conflict" => expect_ok(
            fixture,
            &[
                "files",
                "sample-cli",
                "--add",
                if directory == Some("nested") {
                    "path=nested/source.rs,note=first"
                } else {
                    "path=source.rs,note=first"
                },
                "--author=cli-agent",
            ],
        )?,
        "repeat close with full evidence" => expect_ok(
            fixture,
            &[
                "close",
                "sample-cli",
                "Done",
                "--resolution",
                "Done",
                "--expected-result",
                "Expected",
                "--actual-result",
                "Actual",
                "--author=cli-agent",
            ],
        )?,
        "repeat close" | "release after close" => {
            if case == "release after close" {
                expect_ok(fixture, &["claim", "sample-cli", "--author=cli-agent"])?;
            }
            expect_ok(
                fixture,
                &[
                    "close",
                    "sample-cli",
                    "Done",
                    "--validate-close",
                    "off",
                    "--author=cli-agent",
                ],
            )?;
            if case == "release after close" {
                expect_ok(
                    fixture,
                    &["claim", "sample-cli", "--force", "--author=other-agent"],
                )?;
            }
        }
        _ => {}
    }
    if case == "claim committed before status lock" {
        expect_ok(
            fixture,
            &["claim", "sample-cli", "--author=previous-holder"],
        )?;
    }
    if case == "token budget with no verified retry" {
        let path = fixture.path().join(".agents/pm/tasks/sample-cli.toon");
        let mut item: serde_json::Value = toon_format::decode_default(&fs::read_to_string(&path)?)?;
        item["files"] = serde_json::json!([{"path": "x".repeat(1_100_000)}]);
        fs::write(path, toon_format::encode_default(&item)?)?;
    }
    Ok(())
}

/// Holds the same item lock across refusal probes so any replay would target it.
fn seed_recovery_lock(
    root: &std::path::Path,
    expired: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let locks = root.join(".agents/pm/locks");
    fs::create_dir_all(&locks)?;
    let created = if expired {
        "2000-01-01T00:00:00Z".to_owned()
    } else {
        time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339)?
    };
    fs::write(
        locks.join("sample-cli.lock"),
        serde_json::to_vec(&serde_json::json!({
            "id": "sample-cli", "owner": "fixture", "pid": std::process::id(),
            "created_at": created, "ttl_seconds": 1800, "token": "fixture-lock"
        }))?,
    )?;
    Ok(())
}

fn recovery_probe(
    binary: &std::path::Path,
    cwd: &std::path::Path,
    scope: Option<&std::ffi::OsStr>,
    args: &[&str],
    artifact: Option<&std::ffi::OsStr>,
    attached: bool,
) -> std::io::Result<std::process::Output> {
    let mut command = Command::new(binary);
    command
        .current_dir(cwd)
        .env(
            "PM_COMMAND_SHELL",
            if cfg!(windows) { "cmd" } else { "posix" },
        )
        .env("PM_LOCK_WAIT_MS", "0")
        .env("PM_TELEMETRY_DISABLED", "1")
        .env("PM_SENTRY_DISABLED", "1");
    let path_option = |command: &mut Command, name: &str, path: &std::ffi::OsStr| {
        if attached {
            let mut argument = std::ffi::OsString::from(format!("{name}="));
            argument.push(path);
            command.arg(argument);
        } else {
            command.arg(name).arg(path);
        }
    };
    if let Some(scope) = scope {
        path_option(&mut command, "--pm-path", scope);
    }
    command.args(args);
    if let Some(artifact) = artifact {
        path_option(&mut command, "--artifact-cwd", artifact);
    }
    command.output()
}

const RETRY_PATH_CASES: &[(&[&str], bool)] = &[
    (
        &["create", "--id=sample-cli", "--title=Retry", "--type=Task"],
        false,
    ),
    (&["update", "sample-cli", "--title=Retry", "--json"], false),
    (&["comment", "sample-cli", "Retry"], false),
    (&["claim", "sample-cli", "--json"], false),
    (&["release", "sample-cli", "--json"], false),
    (&["start-task", "sample-cli", "--json"], false),
    (&["pause-task", "sample-cli", "--json"], false),
    (
        &[
            "close",
            "sample-cli",
            "Retry",
            "--validate-close=off",
            "--json",
        ],
        false,
    ),
    (
        &["files", "sample-cli", "--add", "path=a.rs,note=x", "--json"],
        true,
    ),
    (
        &["docs", "sample-cli", "--add", "path=a.md,note=x", "--json"],
        true,
    ),
    (
        &["test", "sample-cli", "--add", "command=fixture", "--json"],
        true,
    ),
    (
        &[
            "item",
            "files",
            "sample-cli",
            "--add",
            "path=a.rs,note=x",
            "--json",
        ],
        true,
    ),
    (
        &[
            "item",
            "docs",
            "sample-cli",
            "--add",
            "path=a.md,note=x",
            "--json",
        ],
        true,
    ),
    (
        &[
            "item",
            "test",
            "sample-cli",
            "--add",
            "command=fixture",
            "--json",
        ],
        true,
    ),
];

const READ_RETRY_CASES: &[(&[&str], &str)] = &[
    (
        &["history", "sample-cli", "--strict-exit", "--json"],
        "invalid_argument_value",
    ),
    (
        &["context", "--section=invalid", "--json"],
        "invalid_argument_value",
    ),
    (
        &["search", "fixture", "--type", "bad-type", "--json"],
        "invalid_argument_value",
    ),
    (
        &[
            "deps",
            "sample-cli",
            "--format=context",
            "--cursor=invalid-cursor",
            "--json",
        ],
        "invalid_query_cursor",
    ),
    (
        &[
            "item",
            "deps",
            "sample-cli",
            "--format=context",
            "--cursor=invalid-cursor",
            "--json",
        ],
        "invalid_query_cursor",
    ),
    (
        &["assurance", "show", "gate", "sample-missing", "--json"],
        "invalid_argument_value",
    ),
];

/// Every native path operand of a retry is checked, including an attached option.
#[cfg(target_os = "linux")]
#[test]
fn retry_refusals_require_exact_path_arguments() -> Result<(), Box<dyn std::error::Error>> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _, path::Path};

    let fixture = workspace()?;
    seed_item(&fixture)?;
    seed_recovery_lock(fixture.path(), false)?;
    let ordinary = fixture.path().as_os_str();
    let raw_tracker = fixture.path().join(OsStr::from_bytes(b"tracker-\xff"));
    std::os::unix::fs::symlink(fixture.path(), &raw_tracker)?;
    let raw_artifact = fixture.path().join(OsStr::from_bytes(b"work-\xff"));
    fs::create_dir(&raw_artifact)?;
    let binary = Path::new(env!("CARGO_BIN_EXE_pm-rust"));

    for &(args, artifact) in RETRY_PATH_CASES {
        let mut args = args.to_vec();
        args.push("--author=cli-agent");
        for attached in [false, true] {
            let mut paths = vec![(
                raw_tracker.as_os_str(),
                artifact.then_some(ordinary),
                "tracker path",
            )];
            if artifact {
                paths.push((ordinary, Some(raw_artifact.as_os_str()), "argument"));
            }
            for (scope, cwd, reason) in paths {
                let output =
                    recovery_probe(binary, fixture.path(), Some(scope), &args, cwd, attached)?;
                assert_retry_omitted(output, &args, 4, "lock_conflict", reason)?;
            }
        }
    }
    for &(args, code) in READ_RETRY_CASES {
        for attached in [false, true] {
            let output = recovery_probe(
                binary,
                fixture.path(),
                Some(raw_tracker.as_os_str()),
                args,
                None,
                attached,
            )?;
            assert_retry_omitted(output, args, 2, code, "tracker path")?;
        }
    }
    let output = recovery_probe(
        binary,
        fixture.path(),
        Some(ordinary),
        &[
            "files",
            "sample-cli",
            "--add",
            "path=a.rs,note=x",
            "--author=cli-agent",
        ],
        Some(raw_artifact.as_os_str()),
        false,
    )?;
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    let text = String::from_utf8(output.stderr)?;
    assert!(text.contains("UTF-8") && !text.contains('\u{fffd}') && !text.contains("pm-rust "));
    Ok(())
}

#[cfg(target_os = "linux")]
fn assert_retry_omitted(
    output: std::process::Output,
    args: &[&str],
    exit: i32,
    code: &str,
    reason: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(output.status.code(), Some(exit), "{args:?} {output:?}");
    let text = String::from_utf8(output.stderr)?;
    let payload: serde_json::Value = serde_json::from_str(&text)?;
    assert_eq!(payload["code"], code, "{args:?} {text}");
    assert!(!text.contains('\u{fffd}'), "{args:?} {text}");
    for key in [
        "attempted_command",
        "normalized_args",
        "next_best_command",
        "suggested_retry",
        "suggested_retry_args",
    ] {
        assert!(payload["recovery"].get(key).is_none(), "{args:?} {text}");
    }
    assert!(payload.get("examples").is_none(), "{args:?} {text}");
    assert!(
        text.contains(reason) && text.contains("UTF-8"),
        "{args:?} {text}"
    );
    Ok(())
}

fn compare_recovery_probe(
    run: impl Fn(&std::path::Path) -> std::io::Result<std::process::Output>,
    baseline: Option<&std::path::Path>,
    args: &[&str],
) -> std::io::Result<std::process::Output> {
    let actual = run(std::path::Path::new(env!("CARGO_BIN_EXE_pm-rust")))?;
    if let Some(baseline) = baseline {
        let expected = run(baseline)?;
        assert_eq!(actual.status, expected.status, "{args:?}");
        assert_eq!(actual.stdout, expected.stdout, "{args:?}");
        assert!(
            actual.stderr == expected.stderr,
            "{args:?}\norigin/main: {}\ncurrent: {}",
            String::from_utf8_lossy(&expected.stderr),
            String::from_utf8_lossy(&actual.stderr),
        );
    }
    Ok(actual)
}

/// Exact argv and cleanup survive the normal renderer, with optional origin/main byte comparison.
#[test]
fn retry_refusals_preserve_representable_output() -> Result<(), Box<dyn std::error::Error>> {
    use std::ffi::OsStr;

    let fixture = workspace()?;
    seed_item(&fixture)?;
    seed_recovery_lock(fixture.path(), false)?;
    let artifact = fixture.path().join("work space-\u{fffd}");
    fs::create_dir(&artifact)?;
    let baseline = std::env::var_os("PM_RUST_BASELINE_BINARY")
        .map(std::path::absolute)
        .transpose()?;
    let probe = |scope, args: &[&str], artifact, attached| {
        compare_recovery_probe(
            |binary| recovery_probe(binary, fixture.path(), scope, args, artifact, attached),
            baseline.as_deref(),
            args,
        )
    };
    for &(args, has_artifact) in RETRY_PATH_CASES {
        let mut args = args.to_vec();
        args.push("--author=cli-agent");
        for attached in [false, true] {
            let artifact = has_artifact.then_some(artifact.as_os_str());
            let output = probe(Some(OsStr::new(".")), &args, artifact, attached)?;
            assert_eq!(output.status.code(), Some(4), "{args:?} {output:?}");
            let refusal: serde_json::Value = serde_json::from_slice(&output.stderr)?;
            assert_eq!(refusal["code"], "lock_conflict", "{args:?} {refusal}");
            let retry = refusal["recovery"]["suggested_retry_args"]
                .as_array()
                .ok_or("retry argv")?;
            if has_artifact {
                let artifact = artifact
                    .and_then(OsStr::to_str)
                    .ok_or("representable artifact path")?;
                assert!(
                    retry
                        .iter()
                        .any(|arg| arg == artifact || arg == &format!("--artifact-cwd={artifact}")),
                    "{args:?} {refusal}"
                );
            }
        }
    }
    for &(args, code) in READ_RETRY_CASES {
        for attached in [false, true] {
            let output = probe(Some(OsStr::new(".")), args, None, attached)?;
            assert_eq!(output.status.code(), Some(2), "{args:?} {output:?}");
            let refusal: serde_json::Value = serde_json::from_slice(&output.stderr)?;
            assert_eq!(refusal["code"], code, "{args:?} {refusal}");
            assert!(
                refusal["recovery"]["suggested_retry"].is_string()
                    || refusal["examples"].as_array().is_some_and(|examples| {
                        examples.iter().any(|example| {
                            example
                                .as_str()
                                .is_some_and(|text| text.starts_with("pm --pm-path "))
                        })
                    }),
                "{args:?} {refusal}"
            );
        }
    }

    seed_recovery_lock(fixture.path(), true)?;
    for args in [
        &["claim", "sample-cli"][..],
        &["release", "sample-cli"][..],
        &["close", "sample-cli", "Done", "--validate-close=off"][..],
    ] {
        for scope in [
            None,
            Some(OsStr::new(".")),
            Some(fixture.path().as_os_str()),
        ] {
            for json in [false, true] {
                let mut args = args.to_vec();
                args.push("--author=cli-agent");
                if json {
                    args.push("--json");
                }
                let output = probe(scope, &args, None, false)?;
                assert_eq!(output.status.code(), Some(4), "{args:?} {output:?}");
                if json {
                    let refusal: serde_json::Value = serde_json::from_slice(&output.stderr)?;
                    assert_eq!(refusal["code"], "stale_lock_requires_override", "{refusal}");
                    let step = refusal["next_steps"][0].as_str().ok_or("cleanup step")?;
                    let parsed = pm_rust::parse_recovery_command(step).ok_or("cleanup argv")?;
                    let mut expected = vec!["pm"];
                    if let Some(scope) = scope {
                        expected.extend(["--pm-path", scope.to_str().ok_or("tracker scope")?]);
                    }
                    expected.extend(["gc", "--scope", "locks"]);
                    assert_eq!(parsed, expected);
                }
            }
        }
    }
    Ok(())
}

/// Withholding a lossy retry preserves the manual cleanup and owner check.
#[cfg(target_os = "linux")]
#[test]
fn stale_lock_advice_preserves_manual_cleanup() -> Result<(), Box<dyn std::error::Error>> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _, path::Path};

    let fixture = workspace()?;
    seed_item(&fixture)?;
    seed_recovery_lock(fixture.path(), true)?;
    let lock = fixture.path().join(".agents/pm/locks/sample-cli.lock");
    let mut lease: serde_json::Value = serde_json::from_slice(&fs::read(&lock)?)?;
    lease["ttl_seconds"] = 2_000_000_000.into();
    fs::write(&lock, serde_json::to_vec(&lease)?)?;
    let artifact = fixture.path().join(OsStr::from_bytes(b"work-\xff"));
    fs::create_dir(&artifact)?;
    let probe = |directory: &Path| {
        recovery_probe(
            Path::new(env!("CARGO_BIN_EXE_pm-rust")),
            fixture.path(),
            Some(OsStr::new(".")),
            &[
                "files",
                "sample-cli",
                "--add",
                "path=a.rs,note=x",
                "--author=cli-agent",
                "--json",
            ],
            Some(directory.as_os_str()),
            false,
        )
    };
    let exact = probe(fixture.path())?;
    assert_eq!(exact.status.code(), Some(4), "{exact:?}");
    let exact: serde_json::Value = serde_json::from_slice(&exact.stderr)?;
    assert_eq!(
        exact["next_steps"][0],
        "Remove locks/sample-cli.lock from the selected tracker once its owner is confirmed gone. pm gc --scope locks keeps receipts with unreadable or undated metadata or whose own TTL has not elapsed.",
        "{exact}"
    );
    let output = probe(&artifact)?;
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    let text = String::from_utf8(output.stderr)?;
    let receipt: serde_json::Value = serde_json::from_str(&text)?;
    assert_eq!(receipt["code"], "stale_lock_requires_override", "{text}");
    assert!(
        text.contains("original argument") && text.contains("UTF-8"),
        "{text}"
    );
    assert_eq!(
        receipt["next_steps"][1],
        "Remove locks/sample-cli.lock from the selected tracker once its owner is confirmed gone.",
        "{text}"
    );
    assert!(
        !receipt["next_steps"].to_string().contains("pm gc"),
        "{text}"
    );
    assert!(
        receipt["recovery"].get("normalized_args").is_none(),
        "{text}"
    );
    assert!(
        receipt["recovery"].get("suggested_retry_args").is_none(),
        "{text}"
    );
    assert!(!text.contains('\u{fffd}'), "{text}");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(lock)?)?,
        lease
    );
    Ok(())
}

/// An explicit tracker path that the shell cannot carry uses readable cleanup guidance.
#[cfg(unix)]
#[test]
fn stale_lock_advice_handles_explicit_control_path() -> Result<(), Box<dyn std::error::Error>> {
    use std::{ffi::OsStr, path::Path};

    let fixture = workspace()?;
    seed_item(&fixture)?;
    seed_recovery_lock(fixture.path(), true)?;
    let parent = tempfile::tempdir()?;
    let scope = OsStr::new("tracker-with\nnewline");
    let project = parent.path().join(scope);
    fs::rename(fixture.keep(), &project)?;
    let output = recovery_probe(
        Path::new(env!("CARGO_BIN_EXE_pm-rust")),
        parent.path(),
        Some(scope),
        &["claim", "sample-cli", "--author=cli-agent", "--json"],
        None,
        false,
    )?;
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    let receipt: serde_json::Value = serde_json::from_slice(&output.stderr)?;
    assert_eq!(receipt["code"], "stale_lock_requires_override", "{receipt}");
    assert_eq!(
        receipt["recovery"]["normalized_args"][1],
        "tracker-with\nnewline"
    );
    assert_eq!(
        receipt["next_steps"],
        serde_json::json!([
            "Run gc with --scope on the same tracker using the original operands.",
            "Add --dry-run to preview cleanup.",
            "Remove the expired lease, then retry the same command."
        ])
    );
    assert!(project.join(".agents/pm/locks/sample-cli.lock").is_file());
    Ok(())
}

/// All three SDK entry points give cleanup scoped to the workspace from a different cwd.
#[test]
fn sdk_stale_lock_cleanup_names_selected_tracker() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = workspace()?;
    seed_item(&fixture)?;
    seed_recovery_lock(fixture.path(), true)?;
    check_sdk_stale_lock_cleanup(fixture.path(), None)
}

#[cfg(unix)]
#[test]
fn sdk_stale_lock_cleanup_omits_unrepresentable_tracker() -> Result<(), Box<dyn std::error::Error>>
{
    use std::ffi::OsStr;
    #[cfg(target_os = "linux")]
    use std::os::unix::ffi::OsStrExt as _;
    let fixture = workspace()?;
    seed_item(&fixture)?;
    seed_recovery_lock(fixture.path(), true)?;
    let container = tempfile::tempdir()?;
    let mut project = fixture.keep();
    let names = [
        // Other Unix file systems, such as APFS on macOS, refuse a name that is not UTF-8.
        #[cfg(target_os = "linux")]
        (OsStr::from_bytes(b"tracker-\xff"), "UTF-8"),
        (OsStr::new("tracker-with\nnewline"), "control character"),
    ];
    for (name, reason) in names {
        let renamed = container.path().join(name);
        fs::rename(project, &renamed)?;
        check_sdk_stale_lock_cleanup(&renamed, Some(reason))?;
        project = renamed;
    }
    Ok(())
}

fn check_sdk_stale_lock_cleanup(
    project: &std::path::Path,
    omission: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    let workspace = pm_rust::Workspace::discover(project)?;
    let request = pm_rust::OwnershipItem {
        id: "sample-cli".to_owned(),
        author: "cli-agent".to_owned(),
        timestamp: None,
        message: None,
        force: false,
        if_available: false,
        provenance_role: None,
    };
    let close = pm_rust::CloseItem {
        reason: "Done".to_owned(),
        fields: pm_rust::CloseFields {
            validate_close: Some("off".to_owned()),
            ..Default::default()
        },
        force_stale_lock: false,
        id: request.id.clone(),
        author: request.author.clone(),
        timestamp: None,
        provenance_role: None,
    };
    for result in [
        workspace.claim(&request).map(|_| ()),
        workspace.release(&request).map(|_| ()),
        workspace.close(close).map(|_| ()),
    ] {
        let Err(pm_rust::PmRustError::OwnershipRefusal { context, .. }) = result else {
            return Err(format!("expected SDK lock refusal, got {result:?}").into());
        };
        assert_eq!(context["code"], "stale_lock_requires_override", "{context}");
        let step = context["next_steps"][0]
            .as_str()
            .ok_or("cleanup guidance")?;
        if let Some(reason) = omission {
            assert!(step.contains(reason), "{context}");
            assert!(
                !context.to_string().contains("gc --scope locks"),
                "{context}"
            );
            assert!(!context.to_string().contains("Add --dry-run"), "{context}");
        } else {
            let parsed = pm_rust::parse_recovery_command(step).ok_or("cleanup argv")?;
            assert_eq!(parsed.first().map(String::as_str), Some("pm"));
            assert_eq!(
                parsed.get(1).map(String::as_str),
                Some("--pm-path"),
                "{parsed:?}"
            );
            let path = std::path::Path::new(parsed.get(2).ok_or("cleanup tracker")?);
            assert!(path.is_absolute(), "{}", path.display());
            assert_eq!(
                pm_rust::Workspace::discover(path)?.pm_root(),
                workspace.pm_root()
            );
            assert_eq!(&parsed[3..], ["gc", "--scope", "locks"]);
        }
    }
    assert!(workspace.pm_root().join("locks/sample-cli.lock").is_file());
    Ok(())
}
