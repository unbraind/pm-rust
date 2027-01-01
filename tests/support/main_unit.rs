#[cfg(unix)]
#[path = "advice_corpus.rs"]
mod advice_corpus;
use clap::Parser as _;

/// Refusal recovery preserves all path bytes and replaces the rejected section occurrence.
#[test]
fn review154_lossless_retry_and_argument_roles() {
    let diagnostic = |payload: &serde_json::Value, text| {
        super::orientation_diagnostic_text(
            payload,
            text,
            super::current_orientation_refusal(payload),
        )
    };
    let command = pm_rust::render_pm_command([
        "--pm-path",
        "tracker\twith\r\ncharacters",
        "context",
        "--token-budget",
        "1000",
    ]);
    let payload =
        serde_json::json!({"recovery":{"normalized_args":["context"],"suggested_retry":command}});
    let displayed = diagnostic(
        &payload,
        format!("diagnostic\ttext\r\n  suggested_retry: {command}\n"),
    );
    assert!(
        displayed.contains(&command),
        "review154: displayed retry must preserve exact path bytes"
    );
    assert!(
        displayed.starts_with("diagnostic text\n"),
        "review154: diagnostic text still sanitizes controls"
    );
    assert_eq!(
        diagnostic(&payload, "diagnostic\r\ntext\r".into()),
        "diagnostic\ntext\\r"
    );
    for flag in ["--pm-path", "--path", "--workspace"] {
        for separator in [" ", "="] {
            let scoped = format!(
                "pm {flag}{separator}{} context",
                pm_rust::quote_command_arg("tracker\twith\r\ncharacters")
            );
            let payload = serde_json::json!({"recovery":{"normalized_args":["context"],"attempted_command":scoped}});
            // The attempt is a report, so its path gets the published cleanup.
            assert_eq!(
                diagnostic(&payload, scoped.clone()),
                scoped.replace('\t', " ").replace("\r\n", "\n")
            );
        }
    }
    let malformed = serde_json::json!({"recovery":{"normalized_args":["context"],"attempted_command":"pm \"unterminated"}});
    assert_eq!(
        diagnostic(&malformed, "diagnostic\ttext".into()),
        "diagnostic text"
    );
    // Terminal escape and bell characters are shown escaped, never emitted raw.
    assert_eq!(
        diagnostic(&malformed, "escape\u{1b}[31m bell\u{7}".into()),
        r"escape\x1b[31m bell\x07"
    );
    let rejected = pm_rust::render_pm_command(["context", "--token-budget", "\u{85}1000"]);
    let numeric = serde_json::json!({"recovery":{"normalized_args":["context"],"attempted_command":rejected}});
    assert_eq!(
        diagnostic(&numeric, rejected.clone()),
        rejected.replace('\u{85}', " "),
        "review154: an attempted command keeps no control character except line breaks"
    );
    let raw = ["context", "--activity-limit", "--path", "--json"].map(str::to_owned);
    assert_eq!(
        super::published_read_arguments(&raw),
        raw,
        "review154: flag-shaped values retain argument roles"
    );
    assert!(
        super::json_requested(&raw),
        "review154: JSON option is independent of rejected value"
    );
}
use serde_json::Map;
use std::collections::BTreeMap;
use std::fs;
use std::io;

use pm_rust::{
    AuthorIdentity, ItemDocument, ItemFilter, ItemMetadata, ListResult, OwnershipItem, Workspace,
};

use super::{Cli, Command, run, write_json_to};

/// Diagnostic selection distinguishes bootstrap values from command and subcommand names.
#[test]
fn orientation_diagnostic_selects_parsed_commands() {
    for (args, current) in [
        (
            &["--author", "fixture", "--pm-path=tracker", "context"][..],
            true,
        ),
        (&["--path=tracker", "deps"], true),
        (&["--path=tracker", "item", "deps"], true),
        (&["--path=tracker", "history"], false),
        (&["--path", "context", "item", "history"], false),
        (&["--path=tracker", "item"], false),
        (&["--path", "context"], false),
    ] {
        let payload = serde_json::json!({"recovery":{"normalized_args":args}});
        assert_eq!(
            super::current_orientation_refusal(&payload),
            current,
            "{args:?}"
        );
    }
    let budget = serde_json::json!({"recovery":{"token_budget":{"requested_tokens":1}}});
    assert!(super::current_orientation_refusal(&budget));
}

/// Orientation dispatch preserves budget exits and opt-in strict history verification.
#[test]
fn orientation_dispatch_boundaries() -> Result<(), Box<dyn std::error::Error>> {
    use clap::Parser as _;
    let root = tempfile::tempdir()?;
    let pm = root.path().join(".agents/pm");
    fs::create_dir_all(pm.join("tasks"))?;
    fs::create_dir(pm.join("history"))?;
    fs::write(pm.join("settings.json"), "{}")?;
    let item = serde_json::json!({"id":"sample-a","title":"Orientation","type":"Task","status":"open","priority":1,"created_at":"2026-08-22T10:00:00.000Z","updated_at":"2026-08-22T10:00:00.000Z"});
    fs::write(
        pm.join("tasks/sample-a.toon"),
        toon_format::encode_default(&item)?,
    )?;
    for (flags, ok) in [
        (
            vec!["context", "--limit", "1", "--json", "--no-extension-health"],
            true,
        ),
        (
            vec!["context", "--token-budget", "1", "--no-extension-health"],
            false,
        ),
        (vec!["history", "sample-a", "--compact"], true),
        (vec!["history", "sample-a", "--full", "--json"], true),
        (vec!["history", "sample-a", "--full", "--compact"], false),
        (vec!["history", "sample-a", "--strict-exit"], false),
        (vec!["history", "sample-a", "--verify"], true),
        (
            vec!["history", "sample-a", "--verify", "--strict-exit"],
            false,
        ),
        (vec!["deps", "sample-a", "--json"], true),
    ] {
        let mut arguments = vec![
            "pm-rust",
            "--workspace",
            root.path().to_str().ok_or("UTF8")?,
        ];
        arguments.extend(flags);
        assert_eq!(run(Cli::try_parse_from(arguments)?).is_ok(), ok);
    }
    Ok(())
}

/// Orientation refusals retain recovery namespaces across invalid values and missing identities.
#[test]
fn orientation_error_recovery_contract() {
    let strings = |args: &[&str]| args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    for suffix in [vec![], vec!["--json"], vec!["--no-tags"]] {
        let mut dangling = strings(&["context", "--section=bad", "--activity-limit", "--section"]);
        dangling.extend(strings(&suffix));
        let mut recovery = super::orientation_error_json(
            "Context --section must be one of hierarchy",
            &serde_json::json!({"code":"invalid_argument_value","recovery":{"allowed_values":["hierarchy"]}}),
            &dangling,
            2,
        );
        super::bind_recovery_examples(&mut recovery);
        // proof-behavior
        assert_eq!(recovery["exit_code"], 2);
        // proof-behavior
        assert_eq!(recovery["refusal"]["rejected_value"], "bad");
        // proof-behavior
        let mut corrected = dangling.clone();
        corrected[1] = "--section=hierarchy".to_owned();
        assert_eq!(
            recovery["examples"],
            serde_json::json!([pm_rust::render_pm_command(corrected), "pm context --help"])
        );
    }
    let absent_value = super::orientation_error_json(
        "Context --section must be one of hierarchy",
        &serde_json::json!({"code":"invalid_argument_value","recovery":{"allowed_values":["hierarchy"]}}),
        &strings(&["context", "--section", "--no-tags", "--section=bad"]),
        2,
    );
    assert_eq!(absent_value["refusal"]["rejected_value"], "--no-tags");
    let why = "Conflict markers break JSONL parsing.";
    let conflict = serde_json::json!({"code":"history_merge_conflict_markers_detected","why":why});
    for encoding in [&[][..], &["--json"]] {
        let mut args = vec!["history", "sample-a"];
        args.extend(encoding);
        let receipt = super::orientation_error_json(
            "History contains merge conflict markers.",
            &conflict,
            &strings(&args),
            1,
        );
        assert_eq!(receipt["why"], why);
    }
    let mut retry = super::orientation_error_json(
        "Context --section must be one of hierarchy",
        &serde_json::json!({"code":"invalid_argument_value","recovery":{"allowed_values":["hierarchy"]}}),
        &strings(&["context", "--section", "bad"]),
        2,
    );
    super::bind_recovery_examples(&mut retry);
    // proof-behavior
    assert_eq!(retry["examples"][0], "pm context --section hierarchy");
    for (args, detail, context) in [
        (
            vec!["context", "--limit", "bad"],
            "--limit must be a non-negative integer",
            serde_json::json!({"code":"invalid_argument_value"}),
        ),
        (
            vec!["deps", "missing"],
            "Item missing not found",
            serde_json::json!({"code":"item_not_found","id":"missing"}),
        ),
        (
            vec!["history", "sample-a", "--strict-exit"],
            "--strict-exit requires --verify (it gates on the verification result).",
            serde_json::json!({}),
        ),
    ] {
        let result = super::orientation_error_json(detail, &context, &strings(&args), 2);
        // proof-behavior
        assert_eq!(result["exit_code"], 2);
        // proof-behavior
        assert!(result["recovery"].is_object());
    }
    // proof-behavior
    assert_eq!(
        super::published_read_arguments([
            "context",
            "--timestamp",
            "ignored",
            "--workspace=ignored",
            "--limit",
            "1"
        ]),
        strings(&["context", "--workspace=ignored", "--limit", "1"])
    );
}

/// One owned argument stream preserves command namespaces, hidden controls and close aliases.
#[test]
fn owned_published_argument_streams() {
    let cases: &[(&[&str], &[&str])] = &[
        (&[], &[]),
        (
            &[
                "--author",
                "fixture",
                "--workspace=selected",
                "context",
                "--json",
            ],
            &["--author", "fixture", "context", "--json"],
        ),
        (
            &[
                "context",
                "--workspace",
                "fixture",
                "--timestamp",
                "clock",
                "--workspace=fixture",
                "--timestamp=clock",
                "--workspace-extra=kept",
                "--timestamp-extra=kept",
                "--json",
            ],
            &[
                "context",
                "--workspace",
                "fixture",
                "--workspace=fixture",
                "--workspace-extra=kept",
                "--timestamp-extra=kept",
                "--json",
            ],
        ),
        (
            &[
                "close",
                "sample-a",
                "--expected",
                "expected",
                "--actual",
                "actual",
                "--json",
            ],
            &[
                "close",
                "sample-a",
                "--expected-result",
                "expected",
                "--actual-result",
                "actual",
                "--json",
            ],
        ),
        (&["item", "deps", "sample-a"], &["deps", "sample-a"]),
        (&["files", "sample-a"], &["item", "files", "sample-a"]),
        (&["docs", "sample-a"], &["item", "docs", "sample-a"]),
        (&["test", "sample-a"], &["item", "test", "sample-a"]),
    ];
    for (input, expected) in cases {
        let arguments: Vec<String> = input.iter().map(|arg| (*arg).to_owned()).collect();
        assert_eq!(super::published_read_arguments(arguments), *expected);
    }
}

#[expect(clippy::too_many_lines, reason = "shared workspace fixture")]
#[test]
fn search_and_collection_dispatch_boundaries() -> Result<(), Box<dyn std::error::Error>> {
    use clap::Parser as _;
    let directory = tempfile::tempdir()?;
    let root = directory.path().join(".agents/pm");
    fs::create_dir_all(root.join("tasks"))?;
    fs::write(root.join("settings.json"), "{}")?;
    fs::create_dir(root.join("history"))?;
    let item = serde_json::json!({"id":"sample-a","title":"Rust search","type":"Task","status":"open","priority":1,"created_at":"2026-08-22T10:00:00.000Z","updated_at":"2026-08-22T10:00:00.000Z"});
    fs::write(
        root.join("tasks/sample-a.toon"),
        toon_format::encode_default(&item)?,
    )?;
    for flags in [
        vec!["search", "rust", "--json"],
        vec!["search", "rust"],
        vec!["files", "sample-a", "--json"],
        vec!["docs", "sample-a"],
        vec!["test", "sample-a", "--list"],
        vec![
            "files",
            "sample-a",
            "--add",
            "src/lib.rs",
            "--author",
            "fixture",
        ],
        vec![
            "docs",
            "sample-a",
            "--add",
            "README.md",
            "--author",
            "fixture",
        ],
        vec![
            "test",
            "sample-a",
            "--add",
            "command=cargo test",
            "--author",
            "fixture",
        ],
    ] {
        let mut args = vec![
            "pm-rust",
            "--workspace",
            directory.path().to_str().ok_or("invalid path")?,
        ];
        args.extend(flags);
        run(Cli::try_parse_from(args)?)?;
    }
    for flags in [
        vec!["search", "rust", "--output-budget", "1"],
        vec!["search", "rust", "--after", "!"],
        vec!["files", "missing"],
        vec!["docs", "missing"],
        vec!["test", "missing"],
    ] {
        let mut args = vec![
            "pm-rust",
            "--workspace",
            directory.path().to_str().ok_or("invalid path")?,
        ];
        args.extend(flags);
        assert!(run(Cli::try_parse_from(args)?).is_err());
    }
    let workspace = pm_rust::Workspace::discover(directory.path())?;
    assert_eq!(
        workspace.get("sample-a")?.metadata.extra["files"][0]["path"],
        "src/lib.rs"
    );
    for (command, flag, value, collection) in [
        ("files", "--remove", "src/lib.rs", "files"),
        ("test", "--remove-index", "1", "tests"),
    ] {
        run(Cli::try_parse_from([
            "pm-rust",
            "--workspace",
            directory.path().to_str().ok_or("invalid path")?,
            command,
            "sample-a",
            flag,
            value,
            "--author",
            "fixture",
        ])?)?;
        assert!(
            workspace
                .get("sample-a")?
                .metadata
                .extra
                .get(collection)
                .and_then(serde_json::Value::as_array)
                .is_none_or(Vec::is_empty)
        );
    }
    let page = workspace.search("rust", &pm_rust::SearchOptions::default())?;
    assert!(super::write_search_to(&mut WriteFailure, &page, true).is_err());
    let unavailable = fs::canonicalize(directory.path().join("absent-cwd"));
    assert!(
        super::run_collection_with_cwd(
            &workspace,
            "files",
            super::CollectionArgs {
                id: "sample-a".to_owned(),
                ..super::CollectionArgs::default()
            },
            unavailable
        )
        .is_err()
    );
    fs::write(root.join("settings.json"), "invalid")?;
    assert!(
        super::run_collection(
            &workspace,
            "files",
            super::CollectionArgs {
                id: "sample-a".to_owned(),
                ..super::CollectionArgs::default()
            }
        )
        .is_err()
    );
    fs::remove_file(root.join("settings.json"))?;
    assert!(super::run_collection(&workspace, "files", super::CollectionArgs::default()).is_err());
    Ok(())
}

/// Search usage refusals distinguish values, required inputs and output-control namespaces.
#[test]
fn search_error_value_and_output_control_guidance() {
    let strings = |args: &[&str]| args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    for (flag, detail, surface) in [
        (
            "--limit",
            "--limit must be a non-negative number",
            "--limit",
        ),
        (
            "--tag",
            "--tag requires at least one non-empty value",
            "--tag",
        ),
        (
            "--output-budget",
            "--output-budget must be a positive integer or unbounded.",
            "search",
        ),
        (
            "--output-limit",
            "--output-limit must be a positive integer or unbounded.",
            "search",
        ),
    ] {
        let args = strings(&["search", " q ", flag, "invalid"]);
        let payload = super::command_error_json(detail, &serde_json::json!({}), &args, 2);
        assert_eq!(payload["code"], "invalid_argument_value");
        assert_eq!(payload["refusal"]["surface"], surface);
        assert_eq!(payload["recovery"]["normalized_args"][1], " q ");
        assert!(payload["next_steps"][0].is_string());
    }
}

/// Structured errors retain closed-domain guidance, command namespaces and omitted values.
#[test]
fn collection_and_search_error_guidance_edges() -> Result<(), Box<dyn std::error::Error>> {
    let strings = |args: &[&str]| args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    for args in [
        strings(&["search", "q", "--type", "Unknown"]),
        strings(&["search", "q", "--json"]),
        strings(&["search", "q", "--type"]),
    ] {
        let context = serde_json::json!({"code":"invalid_argument_value","recovery":{"allowed_values":["Task"]},"examples":["pm search <query> --help"],"next_steps":["Retry"]});
        let payload = super::command_error_json("--type must be Task", &context, &args, 2);
        assert_eq!(
            payload["recovery"]["allowed_values"],
            serde_json::json!(["Task"])
        );
        let mut bytes = Vec::new();
        super::write_cursor_refusal_to(&mut bytes, &payload)?;
        assert!(String::from_utf8(bytes)?.contains("allowed_values: Task"));
    }
    for (detail, context, args) in [
        (
            "Search query must not be empty",
            serde_json::json!({}),
            strings(&["search", ""]),
        ),
        (
            "Invalid --tag value",
            serde_json::json!({}),
            strings(&["search", "q", "--tag", ""]),
        ),
        (
            "Other",
            serde_json::json!({"examples":["pm search <query> --help"]}),
            strings(&["search", "q"]),
        ),
        (
            "Other",
            serde_json::json!({"examples": "custom"}),
            strings(&["search", "q"]),
        ),
        (
            "Other",
            serde_json::json!({"examples": [null, "custom"]}),
            strings(&["search", "q"]),
        ),
        (
            "Item missing not found",
            serde_json::json!({}),
            strings(&["item", "files", "missing"]),
        ),
        (
            "Item missing not found",
            serde_json::json!({"next_steps":["Hint"]}),
            strings(&["item", "docs", "missing"]),
        ),
        (
            "--add requires path",
            serde_json::json!({}),
            strings(&["item", "files", "sample-a", "--add", "scope=x"]),
        ),
        (
            "Invalid scope",
            serde_json::json!({}),
            strings(&["item", "test", "sample-a"]),
        ),
        (
            "Other",
            serde_json::json!({"code":"custom"}),
            strings(&["item", "files", "sample-a"]),
        ),
        (
            "Commander does not recognize option --remove-index for this command path.",
            serde_json::json!({"code":"unknown_option","flag":"--remove-index","value":"--remove-index","recovery":{"candidate_commands":["item test"],"candidate_commands_total":1,"option_scope":"declared_elsewhere"}}),
            strings(&["item", "files", "sample-a", "--remove-index", "1"]),
        ),
    ] {
        let payload = super::command_error_json(detail, &context, &args, 2);
        assert_eq!(payload["exit_code"], 2);
        super::write_cursor_refusal_to(&mut Vec::new(), &payload)?;
    }
    for recovery in [
        serde_json::json!({"allowed_values":"custom","candidate_commands":{}}),
        serde_json::json!({"allowed_values":[null,"Task"]}),
    ] {
        super::write_cursor_refusal_to(&mut Vec::new(), &serde_json::json!({"recovery":recovery}))?;
    }
    Ok(())
}

/// A final rejected flag has no following value to include in its refusal.
#[test]
fn flag_only_refusals_do_not_invent_a_rejected_value() {
    let exclusive = ["claim", "--next", "--start"].map(str::to_owned);
    assert_eq!(
        super::command_refusal_detail("Use --next or --start, not both.", &exclusive, 2),
        serde_json::json!({"surface":"--next", "exit_code":2})
    );
    let args = ["claim", "--next"].map(str::to_owned);
    assert_eq!(
        super::command_refusal_detail("Invalid --next.", &args, 2),
        serde_json::json!({"surface":"--next", "exit_code":2})
    );
    for control in ["--author", "--json"] {
        let args = ["claim", "--start", control].map(str::to_owned);
        assert_eq!(
            super::command_refusal_detail("Invalid --start.", &args, 2),
            serde_json::json!({"surface":"--start", "exit_code":2})
        );
    }
}

/// Every ownership dispatcher propagates malformed settings and missing-item faults.
#[test]
fn ownership_dispatch_preserves_settings_and_alias_errors() -> Result<(), Box<dyn std::error::Error>>
{
    let directory = tempfile::tempdir()?;
    let root = directory.path().join(".agents/pm");
    fs::create_dir_all(&root)?;
    fs::write(root.join("settings.json"), "invalid")?;
    let args = || super::OwnershipArgs {
        id: Some("sample-missing".to_owned()),
        author: Some("fixture-agent".to_owned()),
        timestamp: None,
        message: None,
        force: false,
        json: true,
    };
    for command in [
        Command::Claim {
            args: args(),
            if_available: false,
            next: false,
            start: false,
            selection: super::SelectionArgs::default(),
        },
        Command::Release {
            args: args(),
            pause: false,
        },
        Command::StartTask(args()),
        Command::PauseTask(args()),
    ] {
        assert!(
            run(Cli {
                workspace: directory.path().to_path_buf(),
                command
            })
            .is_err()
        );
    }
    fs::write(root.join("settings.json"), "{}")?;
    for command in [Command::StartTask(args()), Command::PauseTask(args())] {
        assert!(
            run(Cli {
                workspace: directory.path().to_path_buf(),
                command
            })
            .is_err()
        );
    }
    let workspace = pm_rust::Workspace::discover(directory.path())?;
    fs::remove_file(root.join("settings.json"))?;
    assert!(super::ownership_request(&workspace, args(), false).is_err());
    Ok(())
}

/// Recovery metadata deduplicates repeated flags while retaining argument order.
#[test]
fn repeated_flags_are_listed_once_in_refusal_recovery() {
    let args = ["list", "--json", "--json", "value"].map(str::to_owned);
    let payload = super::cursor_error_json("invalid_query_cursor", "invalid", &args);
    assert_eq!(
        payload["recovery"]["provided_fields"],
        serde_json::json!(["--json"])
    );
}

/// Deliberately failing response proves encoding errors reach the caller.
struct SerializationFailure;

impl serde::Serialize for SerializationFailure {
    fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
        Err(serde::ser::Error::custom("response cannot be encoded"))
    }
}

#[test]
fn response_serialization_errors_are_propagated() {
    assert!(write_json_to(&mut Vec::new(), &SerializationFailure).is_err());
}

#[test]
fn published_recovery_strips_both_native_control_spellings() {
    for args in [
        vec![
            "--workspace",
            "fixture",
            "list",
            "--timestamp",
            "clock",
            "--json",
            "--after",
            "bad",
        ],
        vec![
            "--workspace=fixture",
            "list",
            "--timestamp=clock",
            "--json",
            "--after",
            "bad",
        ],
    ] {
        assert_eq!(
            super::published_read_arguments(args.into_iter().map(str::to_owned)),
            ["list", "--json", "--after", "bad"]
        );
    }
    assert_eq!(
        super::published_read_arguments(
            ["--workspace-extra=fixture", "--timestamp-extra=clock"]
                .into_iter()
                .map(str::to_owned)
        ),
        ["--workspace-extra=fixture", "--timestamp-extra=clock"]
    );
}

struct NewlineFailure {
    document_complete: bool,
}

impl io::Write for NewlineFailure {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.document_complete && buffer == b"\n" {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"));
        }
        self.document_complete = buffer.ends_with(b"}");
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct WriteFailure;

impl io::Write for WriteFailure {
    fn write(&mut self, _buffer: &[u8]) -> io::Result<usize> {
        Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct FlushFailure;

impl io::Write for FlushFailure {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
    }
}

#[test]
fn wire_bytes_match_the_shared_renderer_and_carry_the_newline()
-> Result<(), Box<dyn std::error::Error>> {
    let value = serde_json::json!({
        "z": [{}, [], null, true, "line\n\"quoted\"", 30.0, 30.5, 1e20, -0.0, 7],
        "a": 2
    });
    let mut bytes = Vec::new();
    write_json_to(&mut bytes, &value)?;
    let expected = pm_rust::stringify_json(&value, true);
    assert_eq!(String::from_utf8(bytes)?, format!("{expected}\n"));
    assert!(expected.starts_with("{\n  \"z\": [\n    {},\n"));
    Ok(())
}

#[test]
fn refusal_payload_write_errors_are_propagated() {
    // Cursor refusals print their payload to stderr and ignore write errors:
    // a closed diagnostic pipe must not change the exit path.
    let payload = serde_json::json!({"code": "read_output_cursor_stale"});
    assert!(write_json_to(&mut WriteFailure, &payload).is_err());
    assert!(
        write_json_to(
            &mut NewlineFailure {
                document_complete: false,
            },
            &payload,
        )
        .is_err()
    );
    assert!(write_json_to(&mut FlushFailure, &payload).is_err());
}

#[test]
fn trailing_newline_and_flush_errors_are_propagated() {
    let list = ListResult {
        items: Vec::new(),
        count: 0,
        total: 0,
        filters: ItemFilter::default(),
    };
    let item = ItemDocument {
        metadata: ItemMetadata {
            id: "demo".to_owned(),
            title: "Demo".to_owned(),
            description: String::new(),
            item_type: "Task".to_owned(),
            status: "open".to_owned(),
            priority: 1,
            tags: Vec::new(),
            created_at: "2026-08-06T00:00:00Z".to_owned(),
            updated_at: "2026-08-06T00:00:00Z".to_owned(),
            parent: None,
            extra: Map::new(),
        },
        body: String::new(),
    };
    assert!(write_json_to(&mut WriteFailure, &list).is_err());
    assert!(
        write_json_to(
            &mut NewlineFailure {
                document_complete: false,
            },
            &list,
        )
        .is_err()
    );
    assert!(write_json_to(&mut FlushFailure, &list).is_err());
    assert!(write_json_to(&mut WriteFailure, &item).is_err());
    assert!(
        write_json_to(
            &mut NewlineFailure {
                document_complete: false,
            },
            &item,
        )
        .is_err()
    );
    assert!(write_json_to(&mut FlushFailure, &item).is_err());
}

#[test]
fn run_dispatches_create_success_and_error_paths() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().join(".agents/pm");
    fs::create_dir_all(&root)?;
    fs::write(root.join("settings.json"), "{}")?;
    let command = || Cli {
        workspace: directory.path().to_path_buf(),
        command: Command::Create {
            id: "unit-create".to_owned(),
            title: "Unit create".to_owned(),
            description: "description".to_owned(),
            item_type: "Task".to_owned(),
            status: "open".to_owned(),
            priority: 1,
            tags: vec!["unit".to_owned()],
            body: "body".to_owned(),
            author: "unit-agent".to_owned(),
            timestamp: Some("2026-08-07T10:06:30.183Z".to_owned()),
            message: Some("message".to_owned()),
            force_stale_lock: false,
        },
    };
    run(command())?;
    assert!(run(command()).is_err());
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn run_dispatches_every_mutation_and_its_error_halves() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().join(".agents/pm");
    fs::create_dir_all(&root)?;
    fs::write(root.join("settings.json"), "{}")?;
    let cli = |command: Command| Cli {
        workspace: directory.path().to_path_buf(),
        command,
    };

    // Create succeeds once, then the duplicate refusal flows through the
    // payload builder's error propagation.
    run(cli(Command::Create {
        id: "unit-dispatch".to_owned(),
        title: "Dispatch".to_owned(),
        description: String::new(),
        item_type: "Task".to_owned(),
        status: "open".to_owned(),
        priority: 1,
        tags: Vec::new(),
        body: String::new(),
        author: "unit-agent".to_owned(),
        timestamp: Some("2026-08-07T10:06:30.183Z".to_owned()),
        message: None,
        force_stale_lock: false,
    }))?;
    assert!(
        run(cli(Command::Create {
            id: "unit-dispatch".to_owned(),
            title: "Duplicate".to_owned(),
            description: String::new(),
            item_type: "Task".to_owned(),
            status: "open".to_owned(),
            priority: 1,
            tags: Vec::new(),
            body: String::new(),
            author: "unit-agent".to_owned(),
            timestamp: Some("2026-08-07T10:06:30.183Z".to_owned()),
            message: None,
            force_stale_lock: false,
        }))
        .is_err()
    );

    // Update covers both a successful whole-field run and refusals.
    assert!(
        run(cli(Command::Update {
            expect_hash: Vec::new(),
            resolution: None,
            expected_result: None,
            actual_result: None,
            json: false,
            id: "unit-dispatch".to_owned(),
            title: None,
            description: None,
            status: None,
            priority: None,
            tags_csv: None,
            body: None,
            author: Some("unit-agent".to_owned()),
            timestamp: Some("2026-08-07T10:06:30.183Z".to_owned()),
            message: None,
            force_stale_lock: false,
        }))
        .is_err()
    );
    run(cli(Command::Update {
        expect_hash: Vec::new(),
        resolution: None,
        expected_result: None,
        actual_result: None,
        json: false,
        id: "unit-dispatch".to_owned(),
        title: Some("Renamed in dispatch".to_owned()),
        description: None,
        status: None,
        priority: None,
        tags_csv: Some("b,a".to_owned()),
        body: None,
        author: Some("unit-agent".to_owned()),
        timestamp: Some("2026-08-07T10:06:30.183Z".to_owned()),
        message: None,
        force_stale_lock: false,
    }))?;

    // Comment and close cover success plus their typed refusals.
    assert!(
        run(cli(Command::Comment {
            id: "unit-dispatch".to_owned(),
            text: "   ".to_owned(),
            author: Some("unit-agent".to_owned()),
            timestamp: Some("2026-08-07T10:06:30.183Z".to_owned()),
            message: None,
            force_stale_lock: false,
        }))
        .is_err()
    );
    run(cli(Command::Comment {
        id: "unit-dispatch".to_owned(),
        text: "dispatch note".to_owned(),
        author: Some("unit-agent".to_owned()),
        timestamp: Some("2026-08-07T10:06:30.183Z".to_owned()),
        message: None,
        force_stale_lock: false,
    }))?;
    let ownership_args = |author: &str| super::OwnershipArgs {
        id: Some(
            if author.trim().is_empty() {
                "unit-missing"
            } else {
                "unit-dispatch"
            }
            .to_owned(),
        ),
        author: Some(author.to_owned()),
        timestamp: Some("2026-08-07T10:06:30.183Z".to_owned()),
        message: None,
        force: false,
        json: true,
    };
    assert!(
        run(cli(Command::Claim {
            args: ownership_args(" "),
            if_available: false,
            next: false,
            start: false,
            selection: super::SelectionArgs::default(),
        }))
        .is_err()
    );
    run(cli(Command::Claim {
        args: ownership_args("unit-agent"),
        if_available: false,
        next: false,
        start: false,
        selection: super::SelectionArgs::default(),
    }))?;
    assert!(
        run(cli(Command::Release {
            args: ownership_args(" "),
            pause: false
        }))
        .is_err()
    );
    run(cli(Command::Release {
        args: ownership_args("unit-agent"),
        pause: false,
    }))?;
    run(cli(Command::Close {
        id: "unit-dispatch".to_owned(),
        text: None,
        fields: super::CloseArgs::default(),
        reason: Some("dispatch done".to_owned()),
        author: Some("unit-agent".to_owned()),
        timestamp: Some("2026-08-07T10:06:30.183Z".to_owned()),
        force_stale_lock: false,
    }))?;
    assert!(
        run(cli(Command::Close {
            id: "unit-dispatch".to_owned(),
            text: None,
            fields: super::CloseArgs::default(),
            reason: Some("again".to_owned()),
            author: Some("unit-agent".to_owned()),
            timestamp: Some("2026-08-07T10:06:30.183Z".to_owned()),
            force_stale_lock: false,
        }))
        .is_err()
    );

    // Get over an unknown item fails through the read executor.
    assert!(
        run(cli(Command::Get {
            id: "sample-missing".to_owned(),
        }))
        .is_err()
    );
    Ok(())
}

/// Native-only controls are absent from recovery; repeated public flags deduplicate.
#[test]
fn cursor_recovery_arguments_preserve_public_flags() {
    let args = super::published_read_arguments(
        [
            "--workspace",
            "fixture",
            "list",
            "--json",
            "--json",
            "--timestamp",
            "fixed",
            "--after",
            "cursor",
        ]
        .into_iter()
        .map(str::to_owned),
    );
    assert_eq!(args, ["list", "--json", "--json", "--after", "cursor"]);
    let producer = super::cursor_error_json("invalid_query_cursor", "reason", &args);
    assert_eq!(
        producer["recovery"]["provided_fields"],
        serde_json::json!(["--json", "--after"])
    );
    assert!(producer["next_steps"].is_array());
    for cursor in ["--cursor", "--cursor=invalid"] {
        let args = vec![
            "deps".to_owned(),
            "sample-root".to_owned(),
            cursor.to_owned(),
        ];
        let payload = super::cursor_error_json("invalid_query_cursor", "reason", &args);
        assert_eq!(
            payload["next_steps"][0],
            "Repeat the original query without --cursor to obtain a fresh cursor."
        );
    }
    let output = super::cursor_error_json("read_output_cursor_stale", "reason", &args);
    assert!(output.get("next_steps").is_none());
}

/// Only a note conflict with an unencodable original tracker loses replay instructions.
#[cfg(any(unix, windows))]
#[test]
fn cli_note_conflict_checks_non_utf8_tracker_scope_in_memory() {
    use std::path::{Path, PathBuf};

    let malformed = PathBuf::from(super::test_native_path::non_utf8_component());
    let args = ["files", "sample-one", "--json"].map(str::to_owned);
    let context = serde_json::json!({
        "code": "linked_artifact_note_conflict",
        "next_steps": ["normal repair"],
    });
    let detail = "Linked artifact notes disagree.";
    let normal = super::command_error_json(detail, &context, &args, 4);
    assert!(normal["recovery"].is_object());
    for scope in [Path::new("selected-\u{fffd}"), &malformed] {
        let receipt = super::complete_scoped_refusal(&normal, &args, Some(scope));
        assert_eq!(receipt["code"], "linked_artifact_note_conflict");
        if scope == malformed {
            assert_eq!(
                receipt["recovery"],
                serde_json::json!({"provided_fields":["--json"]})
            );
            assert_eq!(receipt["next_steps"][1], "normal repair");
            assert_eq!(receipt["next_steps"].as_array().map(Vec::len), Some(2));
            assert!(receipt["next_steps"][0].as_str().is_some_and(|step| {
                step.contains("tracker path needed by this recovery cannot be encoded as UTF-8")
            }));
        } else {
            assert_eq!(receipt, normal);
        }
    }
}

/// Scope loss filters nested commands while retaining new facts and plain instructions.
#[test]
fn unscoped_recovery_preserves_facts_and_manual_steps() {
    let mut scalar = serde_json::Value::Null;
    super::remove_unscoped_recovery(&mut scalar);
    assert!(scalar.is_null());
    let mut payload = serde_json::json!({
        "recovery": {
            "attempted_command": "pm update item-a",
            "suggested_retry": "pm update item-a --status open",
            "normalized_args": ["update", "item-a"],
            "provided_fields": ["--token-budget"],
            "new_evidence": {"command": "external inspection", "argv": ["inspection"],
                "summary": "pm records this fact in the workspace.",
                "rows": [null, 4, {"future_flag": false}], "empty_list": [], "empty_object": {}},
            "fallback_candidates": [{"command": "pm-rust deps item-a", "reason": "Inspect counts."}],
        },
        "examples": ["pm get item-a", "An item ID such as item-a"],
        "next_steps": ["Run \"pm history item-a\" to inspect the write.", "Run recovery.suggested_retry when available.", "Run pm next for a different item.", "Keep the original flags.", format!("Confirm the lease owner is gone.{}", pm_rust::refusal::STALE_LOCK_GC_SUFFIX)],
    });
    super::remove_unscoped_recovery(&mut payload);
    assert_eq!(
        payload,
        serde_json::json!({
            "recovery": {
                "provided_fields": ["--token-budget"],
                "new_evidence": {"summary": "pm records this fact in the workspace.",
                    "rows": [null, 4, {"future_flag": false}], "empty_list": [], "empty_object": {}},
                "fallback_candidates": [{"reason": "Inspect counts."}],
            },
            "examples": ["An item ID such as item-a"],
            "next_steps": ["Keep the original flags.", "Confirm the lease owner is gone."],
        })
    );
}

/// General prose survives only when it contains no recovery command or command-field reference.
#[test]
fn unscoped_recovery_distinguishes_command_instructions_from_prose() {
    let commands = [
        "pm --help",
        "pm gc --scope locks",
        "pm-rust files item-a --add path=a.rs",
        "Run \"pm history item-a\" to inspect the write.",
        "Retry as pm claim item-a.",
        "Run the suggested pm update, then retry close.",
        "Use pm list to inspect the tracker.",
        "To stop requiring reasons, run: pm config set governance-require-close-reason --policy disabled",
        "For non-terminal reassignment, prefer \"pm claim <ID>\" before running other mutations.",
        "Verify the filters or run pm next to inspect all ready work.",
        "Add keyword terms alongside the inline filters, or use pm list for pure tag/status/type/priority filtering.",
        "Take the item first with a coordinated pm claim --force as the same author only when that takeover is approved.",
        "Run `recovery.suggested_retry` when available.",
        "Use recovery.suggested_retry_args.",
        "Without it, record the evidence with recovery.next_best_command, then repeat the original close.",
        "Remove the lease only after confirming its owner is gone. pm gc --scope locks keeps undated receipts.",
        "Use the selected tracker. See pm history for background.",
        "Ask pm claim to release or hand off item-a.",
        "The recovery.suggested_retry field describes a possible repair.",
    ];
    let advice = [
        "Remove the lease only after confirming its owner is gone.",
        "pm records this fact in the workspace.",
        "pm",
    ];
    let mut payload = serde_json::json!({
        "next_steps": commands.into_iter().chain(advice).collect::<Vec<_>>(),
    });
    super::remove_unscoped_recovery(&mut payload);
    assert_eq!(payload["next_steps"], serde_json::json!(advice));
}

/// An unfamiliar lead-in still withholds the command it introduces.
#[test]
fn unscoped_recovery_withholds_unknown_command_lead_in() {
    for mut payload in [
        serde_json::json!({}),
        serde_json::json!({"code":"stale_lock_requires_override"}),
        serde_json::json!({
            "code":"stale_lock_requires_override",
            "details":{"lock_path":"locks/item-a.lock"}
        }),
    ] {
        payload["next_steps"] = serde_json::json!(["Consider pm gc --scope locks"]);
        super::remove_unscoped_recovery(&mut payload);
        assert!(payload.get("next_steps").is_none(), "{payload}");
    }
}

/// A generic close refusal may still carry evidence that only a later step failed.
#[cfg(any(unix, windows))]
#[test]
fn unscoped_partial_close_fallback_respects_completed_work()
-> Result<(), Box<dyn std::error::Error>> {
    let source = serde_json::json!({
        "code": "command_failed", "exit_code": 4, "title": "Close failed",
        "why": "close completed for item-a before the following step failed. No rollback was performed.",
        "next_steps": ["pm get item-a", pm_rust::refusal::SCOPE_LOSS_STEP, "Inspect the item."],
    });
    let args = ["close", "item-a", "--release-assignment"].map(str::to_owned);
    let scope = std::path::PathBuf::from(super::test_native_path::non_utf8_component());
    let mut structured = source.clone();
    structured["recovery"]["completed_step"] = "update".into();
    for (receipt, step) in [(&source, "close"), (&structured, "update")] {
        let payload = super::complete_scoped_refusal(receipt, &args, Some(&scope));
        assert_eq!(
            payload["next_steps"],
            serde_json::json!([
                format!(
                    "{} The {step} step already completed. Continue with the failed step only.",
                    pm_rust::refusal::SCOPE_LOSS_STEP
                ),
                "Inspect the item.",
            ])
        );
    }
    let mut rendered = Vec::new();
    super::write_command_refusal_to(
        &mut rendered,
        "Close failed",
        &source,
        &args,
        &source,
        Some(&scope),
    )?;
    let text = String::from_utf8(rendered)?;
    assert!(text.contains("The close step already completed. Continue with the failed step only."));
    assert!(text.contains("No rollback was performed."));
    Ok(())
}

/// Successful close guidance requires both exact tracker spelling and renderable argv.
#[cfg(any(unix, windows))]
#[test]
fn close_scope_projection_withholds_unrenderable_completion_hint() {
    use std::path::Path;

    let malformed = super::test_native_path::non_utf8_component();
    let mut omitted = serde_json::json!({"id":"item-a","completion":{"source":"close_time"}});
    let lossy_scope = malformed.to_string_lossy();
    let raw = ["--pm-path", &lossy_scope, "close", "item-a"].map(str::to_owned);
    super::project_close_receipt_scope(&mut omitted, &raw, Path::new(&malformed));
    assert!(omitted["completion"].get("hint").is_none());
    assert!(omitted.get("follow_up").is_none());

    for (scope, replayable) in [("selected\ntracker", false), ("selected tracker", true)] {
        let raw = ["--pm-path", scope, "close", "item-a"].map(str::to_owned);
        let mut receipt = serde_json::json!({"id":"item-a","completion":{
            "source":"close_time","timestamp":"2026-01-01T00:00:00Z","hint":"stale command"
        }});
        super::project_close_receipt_scope(&mut receipt, &raw, Path::new(scope));
        assert_eq!(receipt["completion"]["timestamp"], "2026-01-01T00:00:00Z");
        let hint = receipt["completion"].get("hint");
        if replayable {
            assert!(
                hint.and_then(serde_json::Value::as_str)
                    .is_some_and(|text| {
                        text.contains("selected tracker") && text.contains("--completed-at")
                    })
            );
        } else {
            assert!(hint.is_none());
        }
    }
}

/// Lock guidance keeps its operation and flags when the projected receipt has no retry argv.
#[test]
fn withheld_lock_retry_names_only_the_operation_and_flags() {
    for (operation, expected) in [
        (
            &["update", "item-a", "--title", "discarded value"][..],
            "update with --title",
        ),
        (&["item", "files", "item-a"][..], "item files"),
    ] {
        let raw = ["--pm-path", "selected\ntracker", "--json"]
            .into_iter()
            .chain(operation.iter().copied())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let mut source = serde_json::json!({
            "code":"lock_conflict", "recovery":{"normalized_args":raw}
        });
        super::apply_ownership_guidance(&mut source, &serde_json::json!({"code":"lock_conflict"}));
        assert!(source["recovery"].get("suggested_retry").is_none());
        source["recovery"]["suggested_retry"] = "pm update item-a".into();
        super::preserve_refusal_scope(&mut source, &raw);
        assert!(source["recovery"].get("suggested_retry").is_none());
        assert_eq!(
            source["recovery"]["suggested_retry_args"],
            serde_json::json!(raw)
        );
        let mut payload =
            serde_json::json!({"code":"lock_conflict","next_steps":["Confirm the owner."]});
        super::complete_withheld_recovery(&mut payload, &source, &raw);
        assert_eq!(
            payload["next_steps"],
            serde_json::json!([
                format!("Wait for lock release, then repeat {expected} on the same tracker."),
                "Confirm the owner.",
            ])
        );
    }
}

/// Missing close evidence retains manual steps and avoids duplicate exact-argv guidance.
#[test]
fn withheld_close_retry_removes_references_to_omitted_commands()
-> Result<(), Box<dyn std::error::Error>> {
    let raw = ["--pm-path", "selected\ntracker", "close", "item-a"].map(str::to_owned);
    let mut payload = serde_json::json!({
        "code":"close_validation_missing_fields",
        "recovery":{"missing":["--resolution"]},
        "next_steps":[
            "Run recovery.next_best_command.",
            "Run recovery.suggested_retry.",
            "Keep the original reason."
        ],
    });
    super::complete_withheld_recovery(&mut payload, &serde_json::Value::Null, &raw);
    assert_eq!(
        payload["next_steps"],
        serde_json::json!([
            "Repeat close on the same tracker with --resolution filled in before any argument delimiter.",
            "Keep the original reason.",
        ])
    );
    payload["title"] = "Missing close evidence".into();
    payload["recovery"]["suggested_retry_args"] = serde_json::json!(raw);
    for next_steps in [
        serde_json::json!([]),
        serde_json::json!([super::EXACT_RETRY_STEP]),
    ] {
        payload["next_steps"] = next_steps;
        let mut rendered = Vec::new();
        super::write_cursor_refusal_to(&mut rendered, &payload)?;
        let text = String::from_utf8(rendered)?;
        assert_eq!(text.matches("recovery.suggested_retry_args").count(), 1);
        assert!(text.contains("missing: --resolution"));
    }
    Ok(())
}

/// The cursor refusal carries SDK advice forward when no scoped retry was emitted.
#[test]
fn packet_cursor_refusal_keeps_manual_recovery() {
    let advice = pm_rust::refusal::SCOPE_LOSS_STEP;
    let context = serde_json::json!({
        "code":"invalid_query_cursor", "recovery":{},
        "next_steps":[advice, "Clear DepsOptions::cursor and repeat the query."],
    });
    let args = ["deps", "item-a", "--cursor", "stale"].map(str::to_owned);
    let payload = super::command_error_json("Cursor is stale.", &context, &args, 2);
    assert_eq!(payload["code"], "invalid_query_cursor");
    assert_eq!(payload["exit_code"], 2);
    assert!(
        payload["next_steps"]
            .as_array()
            .is_some_and(|steps| steps.iter().any(|step| step == advice))
    );
}

/// Identity refusal keeps correction advice without replaying a lossy tracker or credentials.
#[cfg(any(unix, windows))]
#[test]
fn identity_refusal_withholds_unrepresentable_scope() -> Result<(), Box<dyn std::error::Error>> {
    let scope = std::path::PathBuf::from(super::test_native_path::non_utf8_component());
    for json in [true, false] {
        let mut raw = [
            "--pm-path",
            &scope.to_string_lossy(),
            "update",
            "item-a",
            "--author=https://fixture:synthetic-token@example.invalid",
        ]
        .map(str::to_owned)
        .to_vec();
        if json {
            raw.push("--json".to_owned());
        }
        let args = super::published_read_arguments(&raw);
        let mut output = Vec::new();
        super::write_identity_refusal(
            &mut output,
            "--author",
            "Identity contains URL credentials",
            &args,
            &raw,
            &scope,
        )?;
        let text = String::from_utf8(output)?;
        assert!(text.contains(pm_rust::refusal::SCOPE_LOSS_STEP));
        assert!(text.contains("Rerun with --author set to a plain name."));
        assert!(!text.contains("synthetic-token"));
        assert!(!text.contains('\u{fffd}'));
        if json {
            let payload: serde_json::Value = serde_json::from_str(&text)?;
            assert_eq!(payload["exit_code"], 2);
            assert_eq!(payload["refusal"]["surface"], "--author");
            assert!(payload["recovery"].get("normalized_args").is_none());
        }
    }
    Ok(())
}

/// Separate author values and enrolled credentials copied into other arguments stay redacted.
#[test]
fn identity_refusal_explains_redacted_other_arguments() -> Result<(), Box<dyn std::error::Error>> {
    let detail = "Identity https://fixture:synthetic-secret@example.invalid has URL credentials";
    for (source, setting, message, warns) in [
        ("default_author", "author_default", "synthetic-secret", true),
        ("PM_AUTHOR", "PM_AUTHOR", "ordinary", false),
    ] {
        let raw = ["claim", "sample-one", "--message", message, "--json"].map(str::to_owned);
        let mut output = Vec::new();
        super::write_identity_refusal(
            &mut output,
            source,
            detail,
            &raw,
            &raw,
            std::path::Path::new("."),
        )?;
        let text = String::from_utf8(output)?;
        assert!(!text.contains("synthetic-secret"), "{text}");
        let receipt: serde_json::Value = serde_json::from_str(&text)?;
        let warning = format!(
            "Correct {setting} with a plain name and check the other arguments before replaying: some were replaced with [redacted]."
        );
        assert_eq!(receipt["next_steps"][0] == warning, warns, "{text}");
        assert!(text.contains(&format!("Rerun with {setting} set to a plain name.")));
    }

    let raw = [
        "claim",
        "sample-one",
        "--author",
        "https://fixture:synthetic-secret@example.invalid",
        "--json",
    ]
    .map(str::to_owned);
    let mut output = Vec::new();
    super::write_identity_refusal(
        &mut output,
        "--author",
        "Identity contains URL credentials",
        &raw,
        &raw,
        std::path::Path::new("."),
    )?;
    let receipt: serde_json::Value = serde_json::from_slice(&output)?;
    assert_eq!(
        receipt["recovery"]["normalized_args"],
        serde_json::json!([
            "claim",
            "sample-one",
            "--author",
            "https://[redacted]@example.invalid",
            "--json"
        ])
    );
    Ok(())
}

/// Recovery advice distinguishes exact argv, rendered retries and usable examples.
#[test]
fn withheld_recovery_names_only_commands_that_remain() {
    let exact = super::EXACT_RETRY_STEP;
    for (command, payload, source, expected) in [
        (
            "close",
            serde_json::json!({
                "code":"close_validation_missing_fields",
                "recovery":{"next_best_command":"pm update item-a","suggested_retry_args":["close"]},
                "next_steps":["Run recovery.next_best_command.", "Run recovery.suggested_retry."]
            }),
            serde_json::json!({"recovery":{"suggested_retry_args":["close"]}}),
            serde_json::json!([exact, "Run recovery.next_best_command."]),
        ),
        (
            "close",
            serde_json::json!({
                "code":"command_failed", "exit_code":4,
                "recovery":{"suggested_retry_args":["close"]}, "next_steps":["Inspect the item."]
            }),
            serde_json::Value::Null,
            serde_json::json!([exact, "Inspect the item."]),
        ),
        (
            "update",
            serde_json::json!({
                "code":"lock_conflict", "recovery":{"suggested_retry":"pm update item-a"},
                "next_steps":["Confirm the owner."]
            }),
            serde_json::json!({"recovery":{"suggested_retry_args":["update"]}}),
            serde_json::json!(["Confirm the owner."]),
        ),
        (
            "close",
            serde_json::json!({
                "code":"duplicate_target_missing", "examples":["pm get item-b"],
                "next_steps":["Check the target."]
            }),
            serde_json::Value::Null,
            serde_json::json!(["Check the target."]),
        ),
    ] {
        let mut payload = payload;
        let raw = [command, "item-a"].map(str::to_owned);
        super::complete_withheld_recovery(&mut payload, &source, &raw);
        assert_eq!(payload["next_steps"], expected, "{payload}");
    }
}

/// Mutation refusals select JSON or escaped prose by their published recovery contract.
#[test]
fn mutation_refusals_select_their_published_encoding() -> Result<(), Box<dyn std::error::Error>> {
    let args = ["update", "item-a"].map(str::to_owned);
    for (code, readable) in [
        ("item_revision_conflict", true),
        ("expect_hash_invalid", true),
        ("expected_revision_duplicate", true),
        ("command_failed", false),
    ] {
        let context = serde_json::json!({"code":code});
        let source = serde_json::json!({
            "code":code, "title":"Update\nrefused", "detail":"detail",
            "recovery":{"provided_fields":["--title\u{7}"]}
        });
        let mut output = Vec::new();
        super::write_command_refusal_to(&mut output, "detail", &context, &args, &source, None)?;
        let text = String::from_utf8(output)?;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&text).is_err(),
            readable,
            "{code}: {text}"
        );
        if readable {
            assert!(text.contains(r"Update\nrefused"), "{text}");
            assert!(text.contains(r"provided_fields: --title\x07"), "{text}");
        }
    }
    Ok(())
}

/// Lossy diagnostics keep the cursor refusal shape before final recovery projection.
#[cfg(any(unix, windows))]
#[test]
fn non_utf8_arguments_publish_the_cursor_refusal_envelope() {
    use std::ffi::OsString;

    let malformed = super::test_native_path::non_utf8_component();
    let mut workspace = OsString::from("--workspace=");
    workspace.push(&malformed);
    let mut after = OsString::from("--after=");
    after.push(&malformed);
    let args = super::published_read_arguments([
        OsString::from("--workspace"),
        malformed,
        workspace,
        OsString::from("list"),
        OsString::from("--json"),
        after,
    ]);
    assert_eq!(args[..2], ["list".to_owned(), "--json".to_owned()]);
    assert!(args[2].starts_with("--after="));
    assert!(args[2].contains('\u{FFFD}'));
    let payload =
        super::cursor_error_json("invalid_query_cursor", "Query cursor is malformed.", &args);
    assert_eq!(payload["exit_code"], 2);
    assert_eq!(payload["code"], "invalid_query_cursor");
    assert_eq!(payload["refusal"]["exit_code"], 2);
    assert_eq!(
        payload["recovery"]["attempted_command"],
        format!("pm list --json {}", pm_rust::quote_command_arg(&args[2]))
    );
    assert!(payload["next_steps"].is_array());
}

/// Closure TOON preserves arrays, nested receipts and write failures.
#[test]
fn closure_toon_nested_arrays_and_io_errors() -> Result<(), Box<dyn std::error::Error>> {
    let value = serde_json::json!({"id":"sample-close","previous_assignee":null,"warnings":["first,second"],"recovery":{"missing":["--resolution"]}});
    let mut bytes = Vec::new();
    super::write_close_toon(&mut bytes, &value, "")?;
    assert_eq!(
        String::from_utf8(bytes)?,
        "id: \"sample-close\"\nwarnings[1]: \"first,second\"\nrecovery:\n  missing[1]: \"--resolution\"\n"
    );
    super::write_close_toon(&mut Vec::new(), &serde_json::json!(null), "")?;
    for value in [
        serde_json::json!({"array":["row"]}),
        serde_json::json!({"nested":{"key":"value"}}),
        serde_json::json!({"key":"value"}),
    ] {
        assert!(super::write_close_toon(&mut WriteFailure, &value, "").is_err());
    }
    Ok(())
}

/// Closure recovery normalizes aliases and quotes complete arguments before projection.
#[test]
fn closure_recovery_and_refusal_boundaries() {
    let detail = "Missing closure evidence. ".repeat(8);
    let long = super::complete_refusal(
        &super::ownership_error_json(
            &detail,
            &serde_json::json!({"code":"close_reason_required"}),
            &["close".to_owned(), "sample-close".to_owned()],
        ),
        &[],
    );
    assert_eq!(
        long["title"].as_str().unwrap_or_default().chars().count(),
        120
    );
    assert!(long["title"].as_str().unwrap_or_default().ends_with("..."));
    assert_eq!(long["detail"], detail);
    let args = super::published_read_arguments([
        "close",
        "sample-close",
        "--expected",
        "value",
        "--actual",
        " ",
        "--validate-close",
        "strict",
        "--json",
    ]);
    assert_eq!(args[2], "--expected-result");
    assert_eq!(args[4], "--actual-result");
    let payload = super::ownership_error_json(
        "Cannot close: missing actual_result (--actual-result).",
        &serde_json::json!({"code":"close_validation_missing_fields","recovery":{"missing":["--actual-result"],"suggested_retry":"pm update sample-close --actual-result value"}}),
        &args,
    );
    assert_eq!(
        payload["recovery"]["missing"],
        serde_json::json!(["--actual-result"])
    );
    assert_eq!(
        super::close_error_refusal(
            "Cannot close: missing actual_result (--actual-result).",
            &payload,
            2
        ),
        serde_json::json!({"surface":"--actual-result","rejected_value":" ","exit_code":2})
    );
    for (payload, detail, expected) in [
        (
            serde_json::json!({}),
            "Failure",
            serde_json::json!({"surface":"close","exit_code":2}),
        ),
        (
            serde_json::json!({"recovery":{"missing":["--resolution"]}}),
            "Failure",
            serde_json::json!({"surface":"--resolution","exit_code":2}),
        ),
        (
            serde_json::json!({"recovery":{"normalized_args":["close","--resolution"]}}),
            "Missing (--resolution).",
            serde_json::json!({"surface":"--resolution","exit_code":2}),
        ),
        (
            serde_json::json!({"flag":"--completed-at","recovery":{"normalized_args":["close","--completed-at","bad"]}}),
            "Invalid date",
            serde_json::json!({"surface":"--completed-at","rejected_value":"bad","exit_code":2}),
        ),
    ] {
        assert_eq!(super::close_error_refusal(detail, &payload, 2), expected);
    }
    for next in ["--json", "--author"] {
        let payload =
            serde_json::json!({"recovery":{"normalized_args":["close","--resolution",next]}});
        assert_eq!(
            super::close_error_refusal("Missing --resolution.", &payload, 2),
            serde_json::json!({"surface":"--resolution","exit_code":2})
        );
    }
}

struct HeaderOnly {
    remaining: usize,
}
impl io::Write for HeaderOnly {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.remaining == 0 {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let size = bytes.len().min(self.remaining);
        self.remaining -= size;
        Ok(size)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
/// Closure output propagates serialization, recursive write and final flush failures.
#[test]
fn closure_receipt_writer_failure_boundaries() -> Result<(), Box<dyn std::error::Error>> {
    use io::Write as _;
    let value = serde_json::json!({"id":"sample-close"});
    for json in [true, false] {
        let mut bytes = Vec::new();
        super::write_close_receipt_to(&mut bytes, &value, json)?;
        assert!(!bytes.is_empty());
        assert!(super::write_close_receipt_to(&mut WriteFailure, &value, json).is_err());
        assert!(super::write_close_receipt_to(&mut FlushFailure, &value, json).is_err());
    }
    let mut writer = HeaderOnly { remaining: 8 };
    assert!(
        super::write_close_toon(
            &mut writer,
            &serde_json::json!({"nested":{"id":"value"}}),
            ""
        )
        .is_err()
    );
    writer.flush()?;
    Ok(())
}

/// List encodings and cursor diagnostics propagate real writer and flush failures.
#[test]
fn list_and_cursor_writers_propagate_io_failures() -> Result<(), Box<dyn std::error::Error>> {
    let value: pm_rust::ListOutput = serde_json::json!({"items":[],"count":0}).into();
    for json in [true, false] {
        super::write_list_to(&mut Vec::new(), &value, json)?;
        assert!(super::write_list_to(&mut WriteFailure, &value, json).is_err());
        assert!(super::write_list_to(&mut FlushFailure, &value, json).is_err());
    }
    for payload in [
        serde_json::json!({}),
        serde_json::json!({"recovery":{"provided_fields":[]}}),
        super::cursor_error_json(
            "invalid_query_cursor",
            "Query cursor is malformed.",
            &["list".to_owned(), "--after".to_owned(), "%%%".to_owned()],
        ),
    ] {
        let mut bytes = Vec::new();
        super::write_cursor_refusal_to(&mut bytes, &payload)?;
        assert!(String::from_utf8(bytes)?.starts_with("Error:"));
        assert!(super::write_cursor_refusal_to(&mut WriteFailure, &payload).is_err());
        assert!(super::write_cursor_refusal_to(&mut FlushFailure, &payload).is_err());
    }
    // The pair-preserving cut keeps the astral pair intact, so bounded JSON
    // carries a compacted prefix with no lone-surrogate escape and the TOON
    // codec renders it (GH-1478).
    let directory = tempfile::tempdir()?;
    let root = directory.path().join(".agents/pm");
    fs::create_dir_all(root.join("tasks"))?;
    fs::write(root.join("settings.json"), "{}")?;
    for index in 0..20 {
        let item = serde_json::json!({"id":format!("demo-{index:04}"),"title":format!("{}😀{}", "x".repeat(239), "y".repeat(300)),"type":"Task","status":"open","priority":1,"created_at":"2026-10-01T00:00:00.000Z","updated_at":"2026-10-01T00:00:00.000Z"});
        fs::write(
            root.join(format!("tasks/demo-{index:04}.toon")),
            toon_format::encode_default(&item)?,
        )?;
    }
    let workspace = pm_rust::Workspace::discover(directory.path())?;
    let cut = workspace.list_page(
        &pm_rust::ItemFilter::default(),
        &pm_rust::ListOptions {
            output_budget: Some("1500".to_owned()),
            ..pm_rust::ListOptions::default()
        },
        "clock",
    )?;
    assert!(!pm_rust::stringify_json(&cut, false).contains("\\ud83d"));
    assert!(pm_rust::stringify_json(&cut, false).contains("x…"));
    assert!(super::write_list_to(&mut Vec::new(), &cut, false).is_ok());
    // A retained malformed override still refuses TOON rendering: the cut
    // machinery keeps the codec rejection for values that were already
    // malformed before compaction (GH-1478 preserves those for the encoder).
    let malformed = pm_rust::ListOutput::with_json_overrides(
        (*cut).clone(),
        std::collections::BTreeMap::from([("/items/0/title".to_owned(), "\"\\ud83d\"".to_owned())]),
    );
    assert!(super::write_list_to(&mut Vec::new(), &malformed, false).is_err());
    Ok(())
}

/// Recovery placeholders use the parsed query after flags and join every positional token.
#[test]
fn search_examples_use_parsed_query() {
    for args in [
        vec!["search", "--type", "Unknown", "rust", "search"],
        vec!["search", "rust", "search", "--type", "Unknown"],
    ] {
        let args = args.into_iter().map(str::to_owned).collect::<Vec<_>>();
        let payload = super::search_error_json(
            "Invalid type",
            &serde_json::json!({"code":"custom","examples":["pm search <query> --type Task --json"]}),
            &args,
            2,
        );
        assert_eq!(
            payload["examples"][0],
            "pm search \"rust search\" --type Task --json"
        );
    }
}
/// Parser context outranks argv order; incomplete contexts never blame an allowed option.
#[test]
fn orientation_argument_context_and_fallback() {
    use clap::error::{ContextKind, ContextValue, ErrorKind};
    let args: Vec<String> = ["history", "sample-a", "--json", "--limit=1", "-v"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let allowed = ["--json", "--limit"];
    let mut error = clap::Error::raw(ErrorKind::UnknownArgument, "synthetic parser context");
    assert_eq!(
        super::rejected_orientation_argument(&error, &args, &allowed),
        "-v"
    );
    error.insert(
        ContextKind::InvalidArg,
        ContextValue::String("extra".to_owned()),
    );
    assert_eq!(
        super::rejected_orientation_argument(&error, &args, &allowed),
        "extra"
    );
    error.insert(
        ContextKind::InvalidArg,
        ContextValue::String("--bogus=value".to_owned()),
    );
    assert_eq!(
        super::rejected_orientation_argument(&error, &args, &allowed),
        "--bogus"
    );
    error.insert(ContextKind::InvalidArg, ContextValue::Strings(vec![]));
    assert_eq!(
        super::rejected_orientation_argument(&error, &args[..4], &allowed),
        "option"
    );
    let fallback: Vec<String> = ["context", "--json", "--bogus=value"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        super::rejected_orientation_argument(&error, &fallback, &allowed),
        "--bogus"
    );
}

/// Assurance dispatch discovers declarations and returns typed missing-operand/read refusals.
#[test]
fn assurance_dispatch_is_read_only() -> Result<(), Box<dyn std::error::Error>> {
    use clap::Parser as _;
    let directory = tempfile::tempdir()?;
    let root = directory.path().join(".agents/pm");
    std::fs::create_dir_all(&root)?;
    std::fs::write(root.join("settings.json"), "{}")?;
    std::fs::write(root.join("assurance.json"), r#"{"gates":[{"id":"known"}]}"#)?;
    for (flags, success) in [
        (vec!["assurance", "list", "gate", "--json"], true),
        (vec!["assurance", "list", "gate"], true),
        (vec!["assurance", "show", "gate", "known", "--json"], true),
        (vec!["assurance", "show", "measurement"], false),
        (
            vec!["assurance", "show", "measurement", "missing", "--json"],
            false,
        ),
    ] {
        let mut args = vec![
            "pm-rust",
            "--workspace",
            directory.path().to_str().ok_or("UTF8")?,
        ];
        args.extend(flags);
        assert_eq!(run(Cli::try_parse_from(args)?).is_ok(), success);
    }
    for recovery in [
        serde_json::Value::Null,
        serde_json::json!({"suggested_retry":"pm assurance list gate"}),
    ] {
        let context = serde_json::json!({"reason":"assurance_evaluation_refused","value":"missing","changed":false,"recovery":recovery});
        let payload = super::command_error_json(
            "missing declaration",
            &context,
            &["assurance".to_owned()],
            2,
        );
        assert_eq!(payload["exit_code"], 2);
        assert_eq!(payload["changed"], false);
    }
    Ok(())
}

/// Retrying a contended mutation must keep an explicitly selected native workspace.
#[test]
fn lock_recovery_keeps_explicit_workspace_scope() {
    for raw in [
        vec!["--workspace", "tracker directory"],
        vec!["--workspace=tracker directory"],
        vec!["--pm-path", "tracker directory"],
        vec!["--pm-path=tracker directory"],
        vec!["--path", "tracker directory"],
        vec!["--path=tracker directory"],
    ] {
        let mut payload = serde_json::json!({"code":"lock_conflict","recovery":{"normalized_args":["comment","sample-one","note"],"suggested_retry_args":["comment","sample-one","note"]}});
        super::preserve_refusal_scope(
            &mut payload,
            &raw.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>(),
        );
        assert_eq!(
            payload["recovery"]["suggested_retry_args"],
            serde_json::json!([
                "--pm-path",
                "tracker directory",
                "comment",
                "sample-one",
                "note"
            ])
        );
    }
    for raw in [
        vec!["comment"],
        vec!["--workspace"],
        vec!["--pm-path"],
        vec!["--path"],
    ] {
        let mut payload = serde_json::json!({});
        super::preserve_refusal_scope(
            &mut payload,
            &raw.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>(),
        );
        assert_eq!(payload, serde_json::json!({}));
    }
}

/// Recovery envelopes preserve literal empty and whitespace values from the invocation.
#[test]
fn close_recovery_preserves_literal_argument_values() {
    for value in [" ", "", " value "] {
        let args = ["close", "sample-close", "--actual-result", value]
            .map(str::to_owned)
            .to_vec();
        let payload = super::command_error_json(
            "Cannot close: missing actual_result (--actual-result).",
            &serde_json::json!({"code":"close_validation_missing_fields","recovery":{"missing":["--actual-result"]}}),
            &args,
            2,
        );
        assert_eq!(
            payload["recovery"]["normalized_args"],
            serde_json::json!(args)
        );
        assert_eq!(payload["refusal"]["rejected_value"], value);
    }
}
/// Canonical packet retry namespaces normalize after scope options, preserving literal values.
#[test]
fn canonical_packet_retry_arguments_are_accepted() -> Result<(), Box<dyn std::error::Error>> {
    for prefix in [vec![], vec!["--pm-path", "."], vec!["--workspace=."]] {
        let mut args = vec!["pm-rust"];
        args.extend(prefix);
        args.extend(["item", "deps", "sample-root", "--output-format", "json"]);
        let normalized =
            super::native_arguments(args.into_iter().map(std::ffi::OsString::from).collect());
        let cli = <super::Cli as clap::Parser>::try_parse_from(normalized)?;
        assert!(
            matches!(cli.command, super::Command::Deps { output_format: Some(format), .. } if format == "json")
        );
    }
    for args in [
        vec![],
        vec!["pm-rust"],
        vec!["pm-rust", "--workspace"],
        vec!["pm-rust", "--workspace", "item"],
        vec!["pm-rust", "--workspace", "item", "deps", "root"],
        vec!["pm-rust", "item", "get", "root"],
        vec!["pm-rust", "deps", "item"],
    ] {
        let args = args
            .into_iter()
            .map(std::ffi::OsString::from)
            .collect::<Vec<_>>();
        assert_eq!(super::native_arguments(args.clone()), args);
    }
    Ok(())
}

/// Canonical comment retry namespaces parse after scope aliases without changing literal text.
#[test]
fn canonical_comment_retry_arguments_are_accepted() -> Result<(), Box<dyn std::error::Error>> {
    for prefix in [vec![], vec!["--pm-path", "."], vec!["--workspace=."]] {
        let mut args = vec!["pm-rust"];
        args.extend(prefix);
        args.extend([
            "item",
            "comments",
            "sample-one",
            " note ",
            "--author",
            "test-agent",
        ]);
        let normalized =
            super::native_arguments(args.into_iter().map(std::ffi::OsString::from).collect());
        let cli = <super::Cli as clap::Parser>::try_parse_from(normalized)?;
        assert!(matches!(cli.command, super::Command::Comment { text, .. } if text == " note "));
    }
    Ok(())
}

/// Budget receipts stay compact and distinguish unavailable advice from a proven minimum.
#[test]
fn packet_recovery_receipts_preserve_verified_evidence() -> Result<(), Box<dyn std::error::Error>> {
    for minimum in [serde_json::json!(123), serde_json::Value::Null] {
        let payload = serde_json::json!({"code":"invalid_argument_value","title":"Budget floor","detail":"Budget floor","required":"Retry","recovery":{"token_budget":{"requested_tokens":1,"feasible_tokens":minimum,"minimum_feasible_tokens":minimum},"suggested_retry":"pm retry","next_best_command":"pm inspect","fallback_candidates":[{"source":"relationship_summary","command":"pm inspect","reason":"Bounded counts"}]}});
        assert_eq!(
            super::command_error_json("Budget floor", &payload, &["deps".to_owned()], 2),
            payload
        );
        let mut output = Vec::new();
        super::write_cursor_refusal_to(&mut output, &payload)?;
        let text = String::from_utf8(output)?;
        assert!(text.contains("minimum_token_budget:"));
        assert!(text.contains("suggested_retry: pm retry"));
        assert!(!text.contains("attempted_command:"));
    }
    for (recovery, retry_line) in [
        (
            serde_json::json!({
                "token_budget":{"requested_tokens":1,"feasible_tokens":123},
                "suggested_retry_args":["item","deps","sample-one","--format","context","--token-budget","123"],
                "fallback_candidates":[{"source":"relationship_summary","reason":"Bounded counts"}]
            }),
            Some("  suggested_retry: "),
        ),
        (
            serde_json::json!({
                "token_budget":{"requested_tokens":1,"feasible_tokens":123},
                "fallback_candidates":[{"source":"relationship_summary","reason":"Bounded counts"}]
            }),
            None,
        ),
    ] {
        let payload = serde_json::json!({"code":"invalid_argument_value","title":"Budget floor","recovery":recovery});
        let mut output = Vec::new();
        super::write_cursor_refusal_to(&mut output, &payload)?;
        let text = String::from_utf8(output)?;
        assert_eq!(
            text.lines()
                .find(|line| line.starts_with("  suggested_retry:")),
            retry_line
        );
        assert!(text.contains("feasible_token_budget: 123"));
        assert!(text.contains("relationship_summary (Bounded counts)"));
        assert!(!text.contains("next_best_command:"));
    }
    let context = serde_json::json!({"code":"invalid_query_cursor","recovery":{"suggested_retry":"pm retry","suggested_retry_args":["deps","a"]}});
    let payload = super::command_error_json(
        "Query cursor is malformed.",
        &context,
        &["deps".to_owned(), "--cursor".to_owned(), "bad".to_owned()],
        2,
    );
    assert_eq!(payload["next_steps"][1], "pm retry");
    let mut output = Vec::new();
    super::write_cursor_refusal_to(&mut output, &payload)?;
    assert!(String::from_utf8(output)?.contains("suggested_retry: pm retry"));
    Ok(())
}

/// Explicit encoding controls take precedence for structured and human refusals.
#[test]
fn explicit_error_encoding_has_the_published_precedence() {
    for (args, expected) in [
        (vec![], false),
        (vec!["--json"], true),
        (vec!["--output-format", "json"], true),
        (vec!["--json", "--output-format", "toon"], false),
        (vec!["--output-format=json"], true),
        (vec!["--output-format=toon"], false),
        (
            vec!["history", "sample-a", "--format", " \u{feff}JSON "],
            true,
        ),
        (vec!["context", "--format=json", "--format="], true),
        (vec!["context", "--format=json", "--format=invalid"], false),
        (vec!["history", "sample-a", "--json=false"], false),
        (vec!["search", "sample", "--", "--json"], false),
        (
            vec!["list", "--format=json", "--output-format=invalid"],
            true,
        ),
        (vec!["list", "--format=json", "--output-format=toon"], false),
        (
            vec![
                "list",
                "--format=toon",
                "--output-format=json",
                "--output-format=",
            ],
            true,
        ),
        (vec!["update", "sample-a", "--title=--json"], false),
    ] {
        assert_eq!(
            super::json_requested(&args.into_iter().map(str::to_owned).collect::<Vec<_>>()),
            expected
        );
    }
}
/// Search refusals retain empty and whitespace argument facts exactly as supplied.
#[test]
fn search_recovery_keeps_literal_argument_values() {
    for value in ["", " ", " padded "] {
        let args = vec!["search".to_owned(), value.to_owned(), "--json".to_owned()];
        let result = super::search_error_json(
            "Search query must not be empty",
            &serde_json::json!({"code":"command_failed"}),
            &args,
            2,
        );
        assert_eq!(
            result["recovery"]["normalized_args"],
            serde_json::json!(args)
        );
        let args = vec![
            "search".to_owned(),
            "rust".to_owned(),
            "--type".to_owned(),
            value.to_owned(),
        ];
        let result =
            super::command_refusal_detail("--type requires at least one non-empty value", &args, 2);
        assert_eq!(result["rejected_value"], value);
    }
}

/// Unknown runtime failures preserve their human fallback and explicit JSON encoding.
#[test]
fn command_refusal_encoding_and_recovery_boundaries() -> Result<(), Box<dyn std::error::Error>> {
    let context = serde_json::json!({"code":"unknown_error"});
    let write = |writer: &mut dyn std::io::Write, args: &[String], payload: &serde_json::Value| {
        super::write_command_refusal_to(writer, "runtime failed", &context, args, payload, None)
    };
    for command in ["context", "assurance"] {
        for json in [false, true] {
            let mut args = vec![command.to_owned()];
            if json {
                args.push("--json".to_owned());
            }
            let payload = super::command_error_json("runtime failed", &context, &args, 1);
            let mut output = Vec::new();
            write(&mut output, &args, &payload)?;
            if json {
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(&output)?["code"],
                    "unknown_error"
                );
            } else {
                assert_eq!(output, b"runtime failed\n");
            }
            assert!(write(&mut WriteFailure, &args, &payload).is_err());
        }
    }
    let args = vec!["context".to_owned()];
    assert_eq!(
        super::command_error_json("runtime failed", &context, &args, 1)["code"],
        "unknown_error"
    );
    for command in ["close", "claim", "context", "search", "item"] {
        let args = vec![
            command.to_owned(),
            "sample-one".to_owned(),
            "--limit".to_owned(),
            "bad".to_owned(),
        ];
        let payload = super::command_error_json(
            "Invalid --limit.",
            &serde_json::json!({"code":"invalid_argument_value"}),
            &args,
            2,
        );
        assert_eq!(payload["exit_code"], 2);
        assert!(payload["refusal"].is_object());
    }
    let bare_cursor = super::command_error_json(
        "cursor invalid",
        &serde_json::json!({"code":"invalid_query_cursor"}),
        &[
            "deps".to_owned(),
            "sample-one".to_owned(),
            "--cursor".to_owned(),
            "bad".to_owned(),
        ],
        2,
    );
    assert_eq!(bare_cursor["code"], "invalid_query_cursor");
    assert!(bare_cursor["recovery"].is_object());
    let context = serde_json::json!({"code":"invalid_query_cursor","recovery":{"suggested_retry":"pm item deps sample-one","scope":"sample-one"}});
    let args = vec![
        "item".to_owned(),
        "deps".to_owned(),
        "sample-one".to_owned(),
    ];
    let payload = super::command_error_json("cursor invalid", &context, &args, 2);
    assert_eq!(payload["recovery"]["scope"], "sample-one");
    assert!(
        payload["next_steps"]
            .as_array()
            .ok_or("steps")?
            .iter()
            .any(|step| step == "pm item deps sample-one")
    );
    super::write_command_refusal_to(
        &mut Vec::new(),
        "cursor invalid",
        &context,
        &args,
        &payload,
        None,
    )?;
    let list: pm_rust::ListOutput = serde_json::json!({"items":[],"count":0}).into();
    assert!(
        super::write_list_to(
            &mut NewlineFailure {
                document_complete: false
            },
            &list,
            true
        )
        .is_err()
    );
    Ok(())
}

/// Every discovery alias is removed before classifying published refusal arguments.
#[test]
fn published_refusal_arguments_strip_all_workspace_aliases() {
    for flag in ["--workspace", "--pm-path", "--path"] {
        for args in [
            vec![
                flag.to_owned(),
                "tracker directory".to_owned(),
                "context".to_owned(),
                "--json".to_owned(),
            ],
            vec![
                format!("{flag}=tracker directory"),
                "context".to_owned(),
                "--json".to_owned(),
            ],
        ] {
            assert_eq!(super::published_read_arguments(args), ["context", "--json"]);
        }
    }
}

/// Session frames retain canonical payloads and propagate real writer/codec failures.
#[test]
fn session_frame_writer_preserves_errors_and_framing() -> Result<(), Box<dyn std::error::Error>> {
    let mut page = pm_rust::SessionPage {
        output: serde_json::json!({"items":[{"title":"example"}],"count":1}).into(),
        receipt: pm_rust::SessionReceipt {
            protocol: "pm-rust/read-session/v1",
            snapshot_sha256: "synthetic".to_owned(),
            source_items: 1,
            source_bytes: 100,
            admitted_memory_bytes: 1000,
            memory_ceiling_bytes: 2000,
            pages: 1,
            complete: true,
        },
    };
    for json in [false, true] {
        let mut bytes = Vec::new();
        super::write_session_page_to(&mut bytes, &page, json)?;
        if json {
            let parsed: serde_json::Value = serde_json::from_slice(&bytes)?;
            assert_eq!(parsed["receipt"]["complete"], true);
        } else {
            assert!(String::from_utf8(bytes)?.ends_with("---\n"));
        }
        assert!(super::write_session_page_to(&mut WriteFailure, &page, json).is_err());
        assert!(super::write_session_page_to(&mut FlushFailure, &page, json).is_err());
    }
    page.output = pm_rust::ListOutput::with_json_overrides(
        (*page.output).clone(),
        std::collections::BTreeMap::from([("/items/0/title".to_owned(), "\"\\ud83d\"".to_owned())]),
    );
    assert!(super::write_session_page_to(&mut Vec::new(), &page, false).is_err());
    Ok(())
}

/// Every workspace operation still refuses missing trackers before reading or writing data.
#[test]
fn native_adapter_workspace_discovery_refusals() -> Result<(), Box<dyn std::error::Error>> {
    use clap::Parser as _;
    let directory = tempfile::tempdir()?;
    let cases: &[&[&str]] = &[
        &["read-session"],
        &["changes"],
        &["assurance", "list", "schema"],
        &["context"],
        &["history", "demo-1"],
        &["deps", "demo-1"],
        &["search", "keyword"],
        &["files", "demo-1"],
        &["docs", "demo-1"],
        &["test", "demo-1"],
        &["list"],
        &["get", "demo-1"],
        &[
            "create", "--id", "demo-1", "--title", "Example", "--type", "Task", "--author",
            "caller",
        ],
        &["update", "demo-1", "--author", "caller"],
        &["comment", "demo-1", "text", "--author", "caller"],
        &["claim", "demo-1"],
        &["release", "demo-1"],
        &["start-task", "demo-1"],
        &["pause-task", "demo-1"],
        &["close", "demo-1", "done", "--author", "caller"],
    ];
    for args in cases {
        let mut arguments = vec![
            "pm-rust".to_owned(),
            "--workspace".to_owned(),
            directory.path().to_string_lossy().into_owned(),
        ];
        arguments.extend(args.iter().map(ToString::to_string));
        let error = run(Cli::try_parse_from(arguments)?)
            .err()
            .ok_or("missing tracker must refuse")?;
        assert!(
            error
                .downcast_ref::<pm_rust::PmRustError>()
                .is_some_and(|error| matches!(error, pm_rust::PmRustError::TrackerNotFound { .. })),
            "{args:?}: {error}"
        );
    }
    assert!(!directory.path().join(".agents").exists());
    Ok(())
}

/// Adapter stdin and output failures are recoverable errors, including broken pipes.
#[test]
fn native_adapter_stdio_refusals() -> Result<(), Box<dyn std::error::Error>> {
    /// A caller-owned stream that fails before yielding any input bytes.
    struct ReadFailure;
    impl io::Read for ReadFailure {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("synthetic read failure"))
        }
    }
    let directory = tempfile::tempdir()?;
    // proof-behavior
    assert!(super::run_adapter_check(&mut ReadFailure, &mut Vec::new(), true).is_err());
    for json in [false, true] {
        // proof-behavior
        assert!(super::run_adapter_check(&mut &b"{}"[..], &mut WriteFailure, json).is_err());
        let valid = br#"{"manifest":{"abi":"pm-native-adapter/1","capabilities":["get"],"max_frame_bytes":4096},"request":{"abi":"pm-native-adapter/1","request_id":"call-1","operation":{"action":"get","id":"demo-1"}}}"#;
        // proof-behavior
        assert!(super::run_adapter_check(&mut &valid[..], &mut FlushFailure, json).is_err());
        for (input, ok) in [(&b"{}"[..], false), (&valid[..], true)] {
            let mut output = Vec::new();
            let result = super::run_with_io(
                Cli {
                    workspace: directory.path().to_path_buf(),
                    command: Command::AdapterCheck { json },
                },
                &mut &input[..],
                &mut output,
            );
            // proof-behavior
            assert_eq!(result.is_ok(), ok);
            if json {
                let value: serde_json::Value = serde_json::from_slice(&output)?;
                // proof-behavior
                assert_eq!(value["ok"], ok);
            } else {
                // proof-behavior
                assert!(String::from_utf8(output)?.contains(if ok {
                    "ok: true"
                } else {
                    "ok: false"
                }));
            }
        }
        let output = serde_json::json!({"ok":true}).into();
        // Fail only the trailing newline, after successful frame emission.
        let mut only_frame = vec![0u8; pm_rust::stringify_json(&output, false).len()];
        if json {
            // proof-behavior
            assert!(
                super::write_adapter_receipt_to(&mut only_frame.as_mut_slice(), &output, json)
                    .is_err()
            );
        }
    }
    let cut = pm_rust::ListOutput::with_json_overrides(
        serde_json::json!({"title":"cut"}),
        std::collections::BTreeMap::from([("/title".to_owned(), "\"\\ud83d\"".to_owned())]),
    );
    // proof-behavior
    assert!(super::write_adapter_receipt_to(&mut Vec::new(), &cut, false).is_err());
    // proof-behavior
    assert!(!directory.path().join(".agents").exists());
    Ok(())
}

/// Query-cost dispatch propagates broken output streams without returning success.
#[test]
fn explain_writer_refusals() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().join(".agents/pm");
    fs::create_dir_all(&root)?;
    fs::write(root.join("settings.json"), "{}")?;
    for json in [false, true] {
        let cli = || Cli {
            workspace: directory.path().to_path_buf(),
            command: Command::Explain {
                read: "list".to_owned(),
                full: false,
                max_entries: 10,
                max_bytes: 1024,
                json,
            },
        };
        assert!(super::run_with_io(cli(), &mut &b""[..], &mut WriteFailure).is_err());
        assert!(super::run_with_io(cli(), &mut &b""[..], &mut FlushFailure).is_err());
    }
    Ok(())
}

/// Incremental CLI pages and refusals retain caller-owned output and cancellation boundaries.
#[test]
fn changes_writer_refusals() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().join(".agents/pm");
    fs::create_dir_all(root.join("history"))?;
    fs::write(root.join("settings.json"), "{}")?;
    for json in [false, true] {
        let cli = || Cli {
            workspace: directory.path().to_path_buf(),
            command: Command::Changes {
                cursor: None,
                limit: 20,
                output_bytes: 65536,
                cancel_file: Some(directory.path().join("absent")),
                json,
            },
        };
        assert!(super::run_with_io(cli(), &mut &b""[..], &mut WriteFailure).is_err());
        assert!(super::run_with_io(cli(), &mut &b""[..], &mut FlushFailure).is_err());
        let mut output = Vec::new();
        super::run_with_io(cli(), &mut &b""[..], &mut output)?;
        let value: serde_json::Value = if json {
            serde_json::from_slice(&output)?
        } else {
            toon_format::decode_default(std::str::from_utf8(&output)?)?
        };
        let page: pm_rust::changes::ChangePage = serde_json::from_value(value)?;
        assert!(page.events.is_empty());
        assert!(page.skipped.is_empty());
        assert!(!page.has_more);
        assert!(!page.next_cursor.is_empty());
        assert!(output.ends_with(b"\n"));

        fs::write(directory.path().join("absent"), b"cancel")?;
        let mut refused_output = Vec::new();
        let error = super::run_with_io(cli(), &mut &b""[..], &mut refused_output)
            .err()
            .ok_or("an existing cancellation marker must refuse before emission")?;
        assert!(matches!(
            error.downcast_ref::<pm_rust::changes::ChangeRefusal>(),
            Some(pm_rust::changes::ChangeRefusal::Cancelled)
        ));
        assert!(refused_output.is_empty());
        fs::remove_file(directory.path().join("absent"))?;
    }
    Ok(())
}

/// Admission stdin, source selection and delivery failures keep typed recovery guidance.
#[test]
fn admission_stdio_refusals() -> Result<(), Box<dyn std::error::Error>> {
    /// An unreadable caller-owned stdin stream.
    struct ReadFailure;
    impl io::Read for ReadFailure {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("read failure"))
        }
    }
    let directory = tempfile::tempdir()?;
    let root = directory.path().join(".agents/pm");
    let cli = |json| Cli {
        workspace: directory.path().to_path_buf(),
        command: Command::PreviewItemMutations { json },
    };
    let error = super::run_with_io(cli(true), &mut ReadFailure, &mut Vec::new())
        .err()
        .ok_or("stdin refusal")?;
    assert_eq!(
        error
            .downcast_ref::<pm_rust::admission::AdmissionRefusal>()
            .ok_or("typed stdin refusal")?
            .code,
        "admission_input"
    );
    let input = serde_json::to_vec(
        &serde_json::json!({"author":"fixture-agent","mutations":[{"op":"create","id":"demo-new","options":{"title":"Fixture","type":"Task","status":"open","priority":2,"createMode":"progressive","parent":"none","assignee":"none","allowDuplicate":true}}]}),
    )?;
    let error = super::run_with_io(cli(true), &mut input.as_slice(), &mut Vec::new())
        .err()
        .ok_or("source refusal")?;
    assert_eq!(
        error
            .downcast_ref::<pm_rust::admission::AdmissionRefusal>()
            .ok_or("typed source refusal")?
            .code,
        "admission_source"
    );
    fs::create_dir_all(&root)?;
    fs::write(root.join("settings.json"), "{}")?;
    fs::write(root.join("settings.json"), "{")?;
    let error = super::run_with_io(cli(true), &mut input.as_slice(), &mut Vec::new())
        .err()
        .ok_or("preview source refusal")?;
    assert_eq!(
        error
            .downcast_ref::<pm_rust::admission::AdmissionRefusal>()
            .ok_or("typed preview source refusal")?
            .code,
        "admission_source"
    );
    fs::write(root.join("settings.json"), "{}")?;
    for json in [false, true] {
        assert!(super::run_with_io(cli(json), &mut input.as_slice(), &mut WriteFailure).is_err());
        assert!(super::run_with_io(cli(json), &mut input.as_slice(), &mut FlushFailure).is_err());
    }
    Ok(())
}

/// Discovery never hides a pipe/write/flush failure as a successful inventory.
#[test]
fn capabilities_writer_refusals() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    for json in [false, true] {
        let refusal = pm_rust::discovery::DiscoveryRequest::from_json(b"null")
            .err()
            .ok_or("invalid request must refuse")?;
        let mut bytes = Vec::new();
        let error = super::write_discovery_to(&mut bytes, Err(refusal), json)
            .err()
            .ok_or("delivery must preserve producer refusal")?;
        // proof-behavior
        assert_eq!(
            error
                .downcast_ref::<pm_rust::discovery::DiscoveryRefusal>()
                .ok_or("typed refusal")?
                .code,
            pm_rust::discovery::DiscoveryRefusalCode::InvalidRequest
        );
        // proof-behavior
        assert!(bytes.is_empty());
        let cli = || Cli {
            workspace: directory.path().join("missing"),
            command: Command::Capabilities {
                protocol: pm_rust::discovery::DISCOVERY_PROTOCOL.into(),
                operation: None,
                output_bytes: pm_rust::discovery::DISCOVERY_MAX_BYTES,
                adapter: None,
                json,
            },
        };
        // proof-behavior
        assert!(super::run_with_io(cli(), &mut &b""[..], &mut WriteFailure).is_err());
        // proof-behavior
        assert!(super::run_with_io(cli(), &mut &b""[..], &mut FlushFailure).is_err());
    }
    let mut response = pm_rust::discovery::discover_capabilities(
        &pm_rust::discovery::DiscoveryRequest::default(),
    )?;
    response.output_bytes = 1;
    for json in [false, true] {
        let mut bytes = Vec::new();
        let error = super::write_discovery_to(&mut bytes, Ok(response.clone()), json)
            .err()
            .ok_or("delivery must refuse an invalid response")?;
        // proof-behavior
        assert!(
            error
                .downcast_ref::<pm_rust::discovery::DiscoveryRefusal>()
                .is_some()
        );
        // proof-behavior
        assert!(bytes.is_empty());
    }
    Ok(())
}
/// Shared refusals suppress duplicate details while only orientation sanitizes controls.
#[test]
fn current_orientation_diagnostics_preserve_other_commands()
-> Result<(), Box<dyn std::error::Error>> {
    for (args, orientation) in [
        (vec!["context"], true),
        (vec!["item", "deps"], true),
        (vec!["item", "test"], false),
        (vec!["history"], false),
        (vec!["claim"], false),
    ] {
        for duplicate in [true, false] {
            let detail = if duplicate {
                "Expected refusal"
            } else {
                "Independent\trefusal"
            };
            let payload = serde_json::json!({"title":"Expected refusal","detail":detail,"recovery":{"normalized_args":args}});
            let mut output = Vec::new();
            super::write_cursor_refusal_to(&mut output, &payload)?;
            let text = String::from_utf8(output)?;
            // proof-behavior
            assert_eq!(
                text.contains("What happened:"),
                !duplicate,
                "review154: main duplicate-detail compaction applies to every command"
            );
            // proof-behavior
            assert_eq!(
                text.contains("Independent\trefusal"),
                !duplicate && !orientation,
                "review154: orientation controls must not alter other command diagnostics"
            );
        }
    }
    Ok(())
}

/// An omitted context intent writes its receipt before returning the budget error.
#[test]
fn context_omission_writes_receipt_before_budget_error() -> Result<(), Box<dyn std::error::Error>> {
    let payload = serde_json::json!({"context_intent":{"result_omitted":true}});
    let mut output = Vec::new();
    let mut diagnostics = Vec::new();
    let result = super::write_context_to(
        &mut output,
        &mut diagnostics,
        &pm_rust::ListOutput::from(payload.clone()),
        true,
    );
    assert!(result.is_err_and(|error| matches!(
        error.downcast_ref::<pm_rust::PmRustError>(),
        Some(pm_rust::PmRustError::OutputBudgetExceeded)
    )));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output)?,
        payload
    );
    assert!(diagnostics.is_empty());
    Ok(())
}

/// Warning frames and refusal metadata retain their encoding and writer error contracts.
#[test]
fn context_warning_rendering_preserves_refusal_metadata() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempfile::tempdir()?;
    let pm = root.path().join(".agents/pm");
    fs::create_dir_all(pm.join("tasks"))?;
    fs::create_dir(pm.join("history"))?;
    for settings in ["{}", r#"{"context":{"activity_limit":0}}"#] {
        fs::write(pm.join("settings.json"), settings)?;
        let result = pm_rust::Workspace::discover(root.path())?.context(
            &pm_rust::ContextOptions {
                no_extension_health: true,
                ..Default::default()
            },
            "2026-08-22T10:00:00.000Z",
        )?;
        for json in [false, true] {
            let mut output = Vec::new();
            let mut diagnostics = Vec::new();
            super::write_context_to(&mut output, &mut diagnostics, &result, json)?;
            assert!(!output.is_empty());
            assert_eq!(diagnostics.is_empty(), settings == "{}");
            assert!(
                super::write_context_to(&mut WriteFailure, &mut Vec::new(), &result, json).is_err()
            );
            assert_eq!(
                super::write_context_to(&mut Vec::new(), &mut WriteFailure, &result, json).is_err(),
                settings != "{}"
            );
        }
    }
    let warning = "synthetic settings warning";
    for json in [false, true] {
        let mut bytes = Vec::new();
        super::write_settings_warning_to(&mut bytes, warning, json)?;
        if json {
            let payload: serde_json::Value = serde_json::from_slice(&bytes)?;
            assert_eq!(payload["type"], "warning");
            assert_eq!(payload["warning_details"][0]["message"], warning);
        } else {
            assert_eq!(String::from_utf8(bytes)?, format!("{warning}\n"));
        }
        assert!(super::write_settings_warning_to(&mut WriteFailure, warning, json).is_err());
    }
    let mut refusal = serde_json::json!({"code":"invalid_argument_value"});
    super::attach_settings_warning(&mut refusal, None);
    assert!(refusal.get("warnings").is_none());
    super::attach_settings_warning(&mut refusal, Some(warning));
    assert_eq!(refusal["code"], "invalid_argument_value");
    assert_eq!(
        refusal["warnings"],
        serde_json::json!(["settings_read_invalid_schema"])
    );
    assert_eq!(refusal["warning_details"][0]["message"], warning);
    for detail in ["merge conflict markers", "invalid item", "item I/O failure"] {
        for json in [false, true] {
            for warning in [None, Some(warning)] {
                let error = std::io::Error::other(detail);
                let mut bytes = Vec::new();
                super::write_runtime_error_to(&mut bytes, &error, warning, json)?;
                if json && warning.is_some() {
                    let payload: serde_json::Value = serde_json::from_slice(&bytes)?;
                    assert_eq!(payload["error"], format!("pm-rust: {detail}"));
                    assert_eq!(
                        payload["warning_details"][0]["message"],
                        warning.unwrap_or_default()
                    );
                } else {
                    assert_eq!(bytes, format!("pm-rust: {detail}\n").as_bytes());
                }
                assert!(
                    super::write_runtime_error_to(&mut WriteFailure, &error, warning, json)
                        .is_err()
                );
            }
        }
    }
    Ok(())
}

/// A rejected foreign close receives ownership guidance and writes no history.
#[test]
fn foreign_close_publishes_ownership_guidance() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().join(".agents/pm");
    fs::create_dir_all(&root)?;
    fs::write(
        root.join("settings.json"),
        r#"{"item_format":"toon","governance":{"preset":"custom","ownership_enforcement":"strict"}}"#,
    )?;
    let workspace = Workspace::discover(directory.path())?;
    workspace.create(serde_json::from_value(serde_json::json!({
        "id":"sample-one","title":"Claimed task","type":"Task","author":"owner"
    }))?)?;
    workspace.claim(&serde_json::from_value(serde_json::json!({
        "id":"sample-one","author":"owner","force":false,"if_available":false
    }))?)?;
    let item = root.join("tasks/sample-one.toon");
    let history = root.join("history/sample-one.jsonl");
    let before = (fs::read(&item)?, fs::read(&history)?);
    let request = serde_json::from_value(serde_json::json!({
        "id":"sample-one","reason":"Done","author":"reviewer"
    }))?;
    let Err(pm_rust::PmRustError::OwnershipRefusal { detail, context }) = workspace.close(request)
    else {
        return Err("expected a foreign close refusal".into());
    };

    let args = ["close", "sample-one", "Done", "--author=reviewer", "--json"].map(str::to_owned);
    let receipt = super::ownership_error_json(&detail, &context, &args);
    assert_eq!(receipt["code"], "ownership_conflict");
    assert_eq!(receipt["exit_code"], 4);
    assert_eq!(receipt["title"], "Ownership conflict");
    assert_eq!(receipt["examples"][0], "pm claim pm-a1b2");
    let guidance = receipt["required"].as_str().ok_or("ownership guidance")?;
    assert!(guidance.starts_with("Run as the assigned owner"));
    assert!(guidance.contains("--force only for an approved override"));
    assert!(receipt["recovery"].get("suggested_retry_args").is_none());
    assert_eq!((fs::read(item)?, fs::read(history)?), before);
    Ok(())
}

/// A credential-shaped scope keeps the original unscoped takeover guidance.
#[test]
fn takeover_guidance_never_replays_a_credential_shaped_scope() {
    let payload = serde_json::json!({
        "code": "release_claim_ended_by_close",
        "item_id": "sample-one",
        "next_steps": ["Refresh ownership", "Use pm claim --force as the same author when approved."],
    });
    let args = [
        "--pm-path",
        "https://fixture:synthetic-secret@example.invalid",
        "release",
        "sample-one",
    ]
    .map(str::to_owned);
    let result = super::complete_refusal(&payload, &args);
    assert!(
        result["next_steps"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|step| {
                step.as_str().is_some_and(|text| {
                    text.contains("pm claim --force") && text.contains("the same tracker")
                })
            })
    );
    assert!(!result.to_string().contains("synthetic-secret"));
    let safe = ["--pm-path", "fixture", "release", "sample-one"];
    for (author, command) in [
        (&[][..], "pm --pm-path fixture claim sample-one --force"),
        (
            &["--author=-alpha"][..],
            "pm --pm-path fixture claim sample-one --force --author=-alpha",
        ),
        (
            &["--author", "reviewer"][..],
            "pm --pm-path fixture claim sample-one --force --author reviewer",
        ),
    ] {
        let args: Vec<_> = safe
            .into_iter()
            .chain(author.iter().copied())
            .map(str::to_owned)
            .collect();
        assert_eq!(
            super::complete_refusal(&payload, &args)["next_steps"][1],
            format!(
                "Take the item first with a coordinated {command} only when that takeover is approved."
            )
        );
    }
}

/// Raw refusal diagnostics use the parser's top-level workspace spelling only.
#[test]
fn parser_refusal_workspace_selection_matches_native_scope()
-> Result<(), Box<dyn std::error::Error>> {
    use clap::Parser as _;
    use std::path::PathBuf;
    for flag in ["--workspace", "--pm-path", "--path"] {
        for folder in ["fixture space", "context", "nested/tracker"] {
            for args in [
                vec![flag.to_owned(), folder.to_owned()],
                vec![format!("{flag}={folder}")],
            ] {
                let parsed = Cli::try_parse_from(
                    std::iter::once("pm-rust".to_owned())
                        .chain(args.clone())
                        .chain(["context".to_owned()]),
                )?;
                // proof-behavior
                assert_eq!(super::native_workspace_path(&args), parsed.workspace);
                let mut refused = args;
                refused.extend([
                    "context".to_owned(),
                    "--output-cursor".to_owned(),
                    "--workspace=unrelated".to_owned(),
                ]);
                // proof-behavior
                assert_eq!(
                    super::native_workspace_path(&refused),
                    PathBuf::from(folder)
                );
            }
        }
    }
    for args in [
        vec![],
        vec!["context", "--path=unrelated"],
        vec!["--", "--path=unrelated"],
        vec!["--unknown"],
        vec!["--workspace"],
        vec!["--pm-path"],
        vec!["--path"],
    ] {
        // proof-behavior
        assert_eq!(super::native_workspace_path(args), PathBuf::from("."));
    }
    #[cfg(any(unix, windows))]
    {
        use std::ffi::OsString;
        let path = super::test_native_path::non_utf8_component();
        for flag in ["--workspace", "--pm-path", "--path"] {
            let mut inline = OsString::from(format!("{flag}="));
            inline.push(&path);
            for args in [vec![OsString::from(flag), path.clone()], vec![inline]] {
                // proof-behavior
                assert_eq!(super::native_workspace_path(args), PathBuf::from(&path));
            }
        }
    }
    Ok(())
}

/// Refusal normalization preserves rejected values and the published path-option parser roles.
#[test]
fn context_refusal_argument_roles() {
    let strings = |args: &[&str]| args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    for args in [
        vec![],
        vec!["list"],
        vec!["context"],
        vec!["context", "--limit", "bad"],
        vec!["context", "--activity-limit", "--workspace", "--json"],
    ] {
        assert!(super::context_path_usage(&strings(&args)).is_none());
    }
    for (args, json, surface) in [
        (
            vec!["context", "--activity-limit", "--path"],
            false,
            "--pm-path",
        ),
        (
            vec!["context", "--activity-limit", "--path", "--json"],
            false,
            "--activity-limit",
        ),
        (
            vec!["context", "--limit", "--pm-path", "tracker", "--json"],
            true,
            "--limit",
        ),
        (
            vec!["context", "--token-budget", "--path=tracker", "--json"],
            true,
            "--token-budget",
        ),
    ] {
        let Some((payload, actual_json)) = super::context_path_usage(&strings(&args)) else {
            assert!(
                super::context_path_usage(&strings(&args)).is_some(),
                "missing parser refusal"
            );
            return;
        };
        assert_eq!(actual_json, json);
        assert_eq!(payload["refusal"]["surface"], surface);
        assert_eq!(payload["code"], "invalid_command_usage");
        assert_eq!(payload.get("why").is_none(), json);
    }
    for (args, expected) in [
        (
            vec!["context", "--max-items", "--path", "--json"],
            "--limit",
        ),
        (
            vec!["context", "--token_budget", "--path=tracker", "--json"],
            "--token-budget",
        ),
    ] {
        let Some((payload, _)) = super::context_path_usage(&strings(&args)) else {
            assert!(super::context_path_usage(&strings(&args)).is_some());
            return;
        };
        assert_eq!(payload["refusal"]["surface"], expected);
        assert_eq!(payload["recovery"]["normalized_args"][1], expected);
    }
    assert_eq!(
        super::orientation_arguments(&strings(&["context", "--max-items=1", "--token_budget=2"])),
        strings(&["context", "--limit=1", "--token-budget=2"])
    );
    for flag in [
        "--activity-limit",
        "--limit",
        "--max-items",
        "--token-budget",
        "--token_budget",
    ] {
        let args = strings(&["context", flag, "--path", "--json"]);
        assert_eq!(super::published_read_arguments(args.clone()), args);
    }
}

/// Bootstrap scope is explicit input, independent of incidental test-runner arguments.
#[test]
fn round6_bootstrap_scope_is_independent_of_harness_arguments() {
    for (raw, expected) in [
        (vec![], vec![]),
        (vec!["--native"], vec![]),
        (vec!["--native", "--", "--workspace=literal"], vec![]),
        (vec!["--native", "close", "--workspace=literal"], vec![]),
        (vec!["--native", "--workspace"], vec![]),
        (
            vec!["--native", "--workspace", "tracker with spaces", "claim"],
            vec!["--pm-path", "tracker with spaces"],
        ),
        (
            vec!["--native", "--workspace=tracker", "claim"],
            vec!["--pm-path", "tracker"],
        ),
    ] {
        let raw = raw.into_iter().map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(super::invocation_scope(&raw), expected, "{raw:?}");
    }
}

/// Scope comes only from bootstrap arguments, never positional or option-valued close text.
#[test]
fn positional_close_text_cannot_select_recovery_workspace() {
    for raw in [
        vec!["close", "sample-one", "--json", "--", "--pm-path=other"],
        vec!["close", "sample-one", "--reason", "--pm-path=other"],
        vec!["close", "sample-one", "--reason", "--pm-path", "other"],
    ] {
        assert!(
            super::invocation_scope(&raw.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>())
                .is_empty()
        );
    }
}

/// String-only producers retain their contract shape while inheriting the selected scope.
#[test]
fn string_only_recovery_retains_scope_without_inventing_arguments()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().join(".agents/pm");
    fs::create_dir_all(&root)?;
    fs::write(root.join("settings.json"), "{}")?;
    let error = run(<Cli as clap::Parser>::try_parse_from([
        "pm-rust",
        "--pm-path",
        directory.path().to_str().ok_or("tracker path")?,
        "history",
        "sample-one",
        "--strict-exit",
        "--json",
    ])?)
    .err()
    .ok_or("expected strict history refusal")?;
    let error = error.downcast::<pm_rust::PmRustError>()?;
    let pm_rust::PmRustError::CommandRefusal {
        detail,
        context,
        exit_code,
    } = *error
    else {
        return Err("expected command refusal".into());
    };
    let args = ["history", "sample-one", "--strict-exit", "--json"].map(str::to_owned);
    let source = super::command_error_json(&detail, &context, &args, exit_code);
    assert!(source["recovery"]["suggested_retry"].is_string());
    for path in ["other", "line\nbreak"] {
        let raw = [
            "--pm-path",
            path,
            "history",
            "sample-one",
            "--strict-exit",
            "--json",
        ]
        .map(str::to_owned);
        let mut payload = source.clone();
        super::preserve_refusal_scope(&mut payload, &raw);
        let retry = payload["recovery"].get("suggested_retry");
        if path.contains('\n') {
            assert!(retry.is_none());
        } else {
            assert_eq!(
                retry.and_then(serde_json::Value::as_str),
                Some("pm --pm-path other history sample-one --strict-exit --json --verify")
            );
        }
        assert!(payload["recovery"].get("suggested_retry_args").is_none());
        assert_eq!(
            payload["recovery"]["normalized_args"],
            serde_json::json!(raw)
        );
    }
    Ok(())
}

/// Long ownership provenance, structured details and pre-scoped retries retain human recovery.
#[test]
fn round5_human_and_scope_refusal_corpus() -> Result<(), Box<dyn std::error::Error>> {
    let holder = "holder".repeat(30);
    let payload = serde_json::json!({"code":"start_blocked_by_open_dependency","title":"Blocked","detail":"Blocked","required":"Close the gate","claimed_by":holder,"claimed_at":"2026-08-22T10:00:00.000Z","claim_source":"unknown","details":{"open_blockers":[{"id":"gate"}]},"examples":["pm get gate"],"recovery":{"normalized_args":["claim","own","--start"],"suggested_retry":"pm get gate"},"next_steps":["pm get gate"]});
    let mut out = vec![];
    super::write_cursor_refusal_to(&mut out, &payload)?;
    let out = String::from_utf8(out)?;
    assert!(out.contains(&format!(
        "Held by: {}...",
        holder.chars().take(120).collect::<String>()
    )));
    assert!(out.contains("Details:\n  {"));
    assert!(out.contains("Examples:"));
    let raw = [
        "--pm-path".to_owned(),
        "tracker".to_owned(),
        "history".to_owned(),
        "own".to_owned(),
    ];
    for retry in [
        "pm --pm-path tracker get own",
        "pm --path tracker get own",
        "external get own",
    ] {
        let mut payload =
            serde_json::json!({"code":"command_failed","recovery":{"suggested_retry":retry}});
        super::preserve_refusal_scope(&mut payload, &raw);
        assert_eq!(payload["recovery"]["suggested_retry"], retry);
    }
    let mut absent = serde_json::json!({"code":"command_failed"});
    super::preserve_refusal_scope(&mut absent, &raw);
    assert!(absent["recovery"].is_null());
    Ok(())
}

/// Partial recovery producers retain usable scope and human guidance when optional arrays are absent.
#[test]
fn round5_partial_recovery_producer_shapes() -> Result<(), Box<dyn std::error::Error>> {
    let raw = ["--pm-path", "tracker", "close", "sample-one"].map(str::to_owned);
    let mut payload = serde_json::json!({"code":"close_validation_missing_fields","title":"Missing evidence","recovery":{"normalized_args":["--pm-path","tracker","close","sample-one"],"provided_fields":["--pm-path"],"next_best_command":"external update"}});
    super::preserve_refusal_scope(&mut payload, &raw);
    assert_eq!(
        payload["recovery"]["provided_fields"],
        serde_json::json!(["--pm-path"])
    );
    assert_eq!(payload["recovery"]["next_best_command"], "external update");
    let mut bytes = vec![];
    super::write_cursor_refusal_to(&mut bytes, &payload)?;
    assert!(String::from_utf8(bytes)?.contains("Missing evidence"));
    payload["recovery"]
        .as_object_mut()
        .ok_or("recovery")?
        .shift_remove("next_best_command");
    let mut bytes = vec![];
    super::write_cursor_refusal_to(&mut bytes, &payload)?;
    assert!(!String::from_utf8(bytes)?.contains("next_best_command:"));
    payload["recovery"]["next_best_command"] = serde_json::json!("pm update sample-one");
    payload["recovery"]["missing"] = serde_json::json!(["reason"]);
    payload["claimed_by"] = serde_json::json!("short-holder");
    super::preserve_refusal_scope(&mut payload, &raw);
    let mut bytes = vec![];
    super::write_cursor_refusal_to(&mut bytes, &payload)?;
    let rendered = String::from_utf8(bytes)?;
    assert!(rendered.contains("missing: reason"));
    assert!(rendered.contains("Held by: short-holder (unknown)"));
    assert!(rendered.contains("next_best_command: pm --pm-path tracker update sample-one"));
    let mut receipt =
        serde_json::json!({"follow_up":{"suggested_command_args":["update","sample-one"]}});
    super::project_close_receipt_scope(&mut receipt, &raw, std::path::Path::new("tracker"));
    assert_eq!(
        receipt["follow_up"]["suggested_command_args"],
        serde_json::json!(["--pm-path", "tracker", "update", "sample-one"])
    );
    let mut retry = serde_json::json!({"recovery":{"suggested_retry_args":["close","sample-one"]}});
    super::apply_close_error_recovery(
        &mut retry,
        &serde_json::json!({}),
        &["close".to_owned(), "sample-one".to_owned()],
    );
    assert_eq!(retry["recovery"]["suggested_retry"], "pm close sample-one");
    // A folder without a tracker keeps its own advice, and absent facts stay absent.
    let untouched = retry.clone();
    super::apply_close_error_recovery(
        &mut retry,
        &serde_json::json!({"code":"tracker_not_initialized","recovery":{"missing":["--reason"]}}),
        &["close".to_owned(), "sample-one".to_owned()],
    );
    assert_eq!(retry, untouched);
    for (reason, retryable) in [("done", true), ("--resolution", false)] {
        let mut fields = serde_json::json!({"recovery":{"missing":["--resolution"]}});
        super::apply_close_error_recovery(
            &mut fields,
            &serde_json::json!({"code":"close_validation_missing_fields"}),
            &["close", "sample-one", "--", reason].map(str::to_owned),
        );
        let recovery = &fields["recovery"];
        assert_eq!(recovery["missing"], serde_json::json!(["--resolution"]));
        assert!(recovery.get("provided_fields").is_none());
        assert_eq!(recovery.get("suggested_retry").is_some(), retryable);
    }
    retry["recovery"]["suggested_retry_args"] =
        serde_json::json!(["--pm-path", "tracker", "close", "sample-one"]);
    super::apply_close_error_recovery(
        &mut retry,
        &serde_json::json!({}),
        &["close".to_owned(), "sample-one".to_owned()],
    );
    assert_eq!(retry["recovery"]["suggested_retry"], "pm close sample-one");
    super::project_close_receipt_scope(&mut receipt, &raw, std::path::Path::new("tracker"));
    assert_eq!(
        receipt["follow_up"]["suggested_command_args"],
        serde_json::json!(["--pm-path", "tracker", "update", "sample-one"])
    );
    let mut parts = vec![];
    super::append_recovery_domains(
        &mut parts,
        &serde_json::json!({"allowed_values":(0..13).map(|i|format!("choice-{i}")).collect::<Vec<_>>()}),
    );
    assert!(
        parts
            .iter()
            .any(|part| part.contains("allowed_values_omitted: 5"))
    );
    assert!(!parts[0].contains("choice-8"));
    assert_eq!(
        super::invocation_scope(&["--".to_owned(), "--pm-path=ignored".to_owned()]),
        Vec::<String>::new()
    );
    Ok(())
}

/// Historical non-object comment entries remain intact when the CLI indexes a new comment receipt.
#[test]
fn round5_historical_comment_receipt_preserves_scalar_rows()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join(".agents/pm");
    fs::create_dir_all(root.join("tasks"))?;
    fs::create_dir(root.join("history"))?;
    fs::write(root.join("settings.json"), "{}")?;
    let item = serde_json::json!({"id":"sample-a","title":"Comments","type":"Task","status":"open","priority":2,"created_at":"2026-08-22T10:00:00.000Z","updated_at":"2026-08-22T10:00:00.000Z","comments":[null,"legacy"]});
    fs::write(
        root.join("tasks/sample-a.toon"),
        toon_format::encode_default(&item)?,
    )?;
    let workspace = pm_rust::Workspace::discover(temp.path())?;
    let identity =
        pm_rust::AuthorIdentity::resolve(Some("alpha"), None, &std::collections::BTreeMap::new());
    let output = super::comment_payload(
        &workspace,
        &identity,
        &pm_rust::CommentItem {
            id: "sample-a".to_owned(),
            text: "New comment".to_owned(),
            author: "alpha".to_owned(),
            timestamp: Some("2026-08-22T10:00:00.000Z".to_owned()),
            message: None,
            provenance_role: None,
            force_stale_lock: false,
        },
    )?;
    let comments = output["item"]["comments"]
        .as_array()
        .ok_or("comment rows")?;
    assert!(comments.contains(&serde_json::Value::Null));
    assert!(comments.contains(&serde_json::json!("legacy")));
    assert!(
        comments
            .iter()
            .any(|row| row["text"] == "New comment" && row["index"].is_number())
    );
    Ok(())
}

/// A real intervening claim contributes ownership fields to the two-step close receipt only once.
#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one fixture checks the close receipt across release, an intervening claim, and reopen"
)]
fn round5_close_release_receipt_counts_an_intervening_claim()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join(".agents/pm");
    fs::create_dir_all(&root)?;
    fs::write(root.join("settings.json"), "{}")?;
    run(Cli::try_parse_from([
        "pm-rust",
        "--workspace",
        temp.path().to_str().ok_or("workspace")?,
        "create",
        "--id",
        "sample-one",
        "--title",
        "Closure",
        "--type",
        "Task",
        "--author",
        "alpha",
        "--timestamp",
        "2026-08-22T10:00:00.000Z",
    ])?)?;
    let workspace = pm_rust::Workspace::discover(temp.path())?;
    let closed = workspace.close(pm_rust::CloseItem {
        id: "sample-one".to_owned(),
        reason: "Done".to_owned(),
        author: "alpha".to_owned(),
        timestamp: Some("2026-08-22T10:00:01.000Z".to_owned()),
        provenance_role: None,
        fields: pm_rust::CloseFields {
            validate_close: Some("off".to_owned()),
            ..Default::default()
        },
        force_stale_lock: false,
    })?;
    let request = pm_rust::OwnershipItem {
        id: "sample-one".to_owned(),
        author: "alpha".to_owned(),
        timestamp: Some("2026-08-22T10:00:02.000Z".to_owned()),
        message: None,
        force: true,
        if_available: false,
        provenance_role: None,
    };
    let close_release = OwnershipItem {
        timestamp: Some(closed.item.metadata.updated_at.clone()),
        ..request.clone()
    };
    let identity = || AuthorIdentity::resolve(Some(&request.author), None, &BTreeMap::new());
    let release = super::release_after_close(&workspace, &close_release, identity())?;
    assert_eq!(release.changed_field_count, 0);
    assert_eq!(
        release.item.metadata.updated_at,
        closed.item.metadata.updated_at
    );
    assert_eq!(
        super::close_release_changed_field_count(
            &closed.close_changed_fields,
            release.changed_field_count
        ),
        4
    );
    workspace.claim(&request)?;
    let release = super::release_after_close(&workspace, &close_release, identity())?;
    assert_eq!(release.changed_field_count, 2);
    assert_eq!(
        Some(&release.item.metadata.updated_at),
        request.timestamp.as_ref()
    );
    assert_eq!(
        super::close_release_changed_field_count(
            &closed.close_changed_fields,
            release.changed_field_count
        ),
        6
    );
    let mut foreign = request.clone();
    "beta".clone_into(&mut foreign.author);
    workspace.claim(&foreign)?;
    fs::write(
        root.join("settings.json"),
        r#"{"governance":{"preset":"strict"}}"#,
    )?;
    let path = root.join("history/sample-one.jsonl");
    let before = (workspace.get("sample-one")?, fs::read(&path)?);
    let error = super::release_after_close(
        &workspace,
        &pm_rust::OwnershipItem {
            force: false,
            ..request.clone()
        },
        AuthorIdentity::resolve(Some(&request.author), None, &BTreeMap::new()),
    )
    .err()
    .ok_or("foreign assignment was released")?;
    let pm_rust::PmRustError::CommandRefusal { context, .. } = error else {
        return Err(format!("unexpected release error: {error}").into());
    };
    assert_eq!(context["item_id"], "sample-one");
    assert!(
        context["why"]
            .as_str()
            .is_some_and(|why| why.contains("close completed"))
    );
    assert_eq!(before.0.metadata.status, "closed");
    assert_eq!((workspace.get("sample-one")?, fs::read(&path)?), before);
    assert_reopened_close_receipt(&workspace, &foreign, &closed)?;
    let mut duplicate_fields = closed.close_changed_fields;
    duplicate_fields.extend(["assignee".to_owned(), "claim_principal".to_owned()]);
    assert_eq!(
        super::close_release_changed_field_count(&duplicate_fields, release.changed_field_count),
        6
    );
    Ok(())
}

/// Closing is safe to retry only while the close step has not committed.
#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one fixture follows the close boundary through release-only recovery"
)]
fn close_lock_retry_tracks_the_failed_step() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join(".agents/pm");
    let locks = root.join("locks");
    fs::create_dir_all(&locks)?;
    fs::write(root.join("settings.json"), r#"{"locks":{"wait_ms":0}}"#)?;
    let workspace = Workspace::discover(temp.path())?;
    workspace.create(serde_json::from_value(serde_json::json!({
        "id":"sample-one","title":"Close contention","type":"Task","author":"alpha"
    }))?)?;
    let close: pm_rust::CloseItem = serde_json::from_value(serde_json::json!({
        "id":"sample-one","reason":"Done","author":"alpha"
    }))?;
    let request: OwnershipItem = serde_json::from_value(serde_json::json!({
        "id":"sample-one","author":"alpha","force":false,"if_available":false
    }))?;
    workspace.claim(&request)?;
    let identity = AuthorIdentity::resolve(Some("alpha"), None, &BTreeMap::new());
    let args = [
        "close",
        "sample-one",
        "Done",
        "--release-assignment",
        "--json",
    ]
    .map(str::to_owned);
    let path = locks.join("sample-one.lock");
    let raw = serde_json::json!({"id":"sample-one","pid":1,"owner":"fixture","created_at":pm_rust::current_timestamp(),"ttl_seconds":1800}).to_string();
    fs::write(&path, &raw)?;
    let precommit_error = workspace
        .close(close.clone())
        .err()
        .ok_or("blocked close")?;
    assert!(matches!(
        precommit_error,
        pm_rust::PmRustError::LockConflict { .. }
    ));
    let before_commit = super::ownership_error_json(
        &precommit_error.to_string(),
        &serde_json::json!({"code":"lock_conflict"}),
        &args,
    );
    assert_eq!(
        before_commit["recovery"]["suggested_retry_args"],
        serde_json::json!(args)
    );
    fs::remove_file(&path)?;
    let closed = workspace.close(close)?.item;
    assert_eq!(closed.metadata.status, "closed");
    assert!(!closed.metadata.extra.contains_key("assignee"));
    // Simulate an assignment made between the close and release steps.
    workspace.claim(&OwnershipItem {
        force: true,
        ..request.clone()
    })?;
    let history = root.join("history/sample-one.jsonl");
    let committed = fs::read(&history)?;
    fs::write(&path, &raw)?;
    let error = super::release_after_close(&workspace, &request, identity)
        .err()
        .ok_or("the release should have encountered contention")?;
    let pm_rust::PmRustError::CommandRefusal {
        detail,
        exit_code,
        context,
    } = error
    else {
        return Err(format!("unexpected release error: {error}").into());
    };
    let after_commit = super::command_error_json(&detail, &context, &args, exit_code);
    assert_eq!(after_commit["code"], "lock_conflict");
    assert_eq!(after_commit["exit_code"], 4);
    assert_eq!(
        after_commit["recovery"]["attempted_command"],
        before_commit["recovery"]["attempted_command"]
    );
    assert_eq!(after_commit["recovery"]["retry_after_ms"], 250);
    let recovery = after_commit["recovery"].as_object().ok_or("recovery")?;
    for key in ["suggested_retry_args", "suggested_retry"] {
        assert!(!recovery.contains_key(key));
    }
    assert_eq!(
        after_commit["examples"],
        serde_json::json!(["pm release --help"])
    );
    assert!(
        after_commit["required"]
            .to_string()
            .contains("retry the release step")
    );
    let required = after_commit["required"]
        .as_str()
        .ok_or("release guidance")?;
    assert!(required.contains("verify current ownership"));
    assert!(required.contains("If the original assignment is gone or has changed, stop."));
    assert!(after_commit["why"].to_string().contains("close completed"));
    let scoped_args = ["--pm-path", ".agents/pm"]
        .map(str::to_owned)
        .into_iter()
        .chain(args)
        .collect::<Vec<_>>();
    let scoped = super::complete_refusal(&after_commit, &scoped_args);
    assert_eq!(scoped["examples"], after_commit["examples"]);
    assert_eq!(
        scoped["recovery"]["normalized_args"],
        serde_json::json!(scoped_args)
    );
    assert!(scoped["recovery"].get("suggested_retry").is_none());
    assert_eq!(fs::read_to_string(&path)?, raw);

    assert_close_stale_release_recovery(&workspace, &request, &path, &raw, &scoped_args)?;
    assert_eq!(fs::read(&history)?, committed);
    assert_eq!(
        workspace.get("sample-one")?.metadata.extra["assignee"],
        "alpha"
    );
    fs::remove_file(path)?;
    let released = workspace.release(&request)?;
    assert_eq!(released.item.metadata.status, "closed");
    assert!(!released.item.metadata.extra.contains_key("assignee"));
    let after = fs::read_to_string(history)?;
    let release = after
        .as_bytes()
        .strip_prefix(committed.as_slice())
        .ok_or("unchanged history prefix")?;
    let entries = std::str::from_utf8(release)?.lines().collect::<Vec<_>>();
    assert_eq!(entries.len(), 1);
    let entry: serde_json::Value = serde_json::from_str(entries[0])?;
    assert_eq!(entry["op"], "release");
    Ok(())
}

/// A typed fence conflict uses the release-only CLI envelope after close commits.
#[test]
fn close_release_fence_conflict_preserves_cli_recovery() -> Result<(), Box<dyn std::error::Error>> {
    let error = pm_rust::completed_step_failure(
        pm_rust::PmRustError::LockConflict {
            id: "sample-one".to_owned(),
        },
        "sample-one",
        "close",
    );
    let pm_rust::PmRustError::CommandRefusal {
        detail,
        context,
        exit_code,
    } = error
    else {
        return Err("expected a partial release refusal".into());
    };
    assert_eq!(context["completed_step"], "close");
    let args = [
        "close",
        "sample-one",
        "Done",
        "--release-assignment",
        "--json",
    ]
    .map(str::to_owned);
    let receipt = super::command_error_json(&detail, &context, &args, exit_code);
    assert_eq!(receipt["code"], "lock_conflict");
    assert_eq!(receipt["exit_code"], 4);
    assert!(
        receipt["why"]
            .as_str()
            .ok_or("completed step")?
            .contains("close completed")
    );
    assert_eq!(receipt["recovery"]["retry_after_ms"], 250);
    assert!(receipt["recovery"].get("suggested_retry_args").is_none());
    assert_eq!(
        receipt["examples"],
        serde_json::json!(["pm release --help"])
    );
    assert!(
        receipt["required"]
            .as_str()
            .ok_or("release guidance")?
            .contains("retry the release step")
    );
    Ok(())
}

/// Release contention after a completed pause update leaves no full-command retry.
#[test]
fn pause_release_fence_conflict_suppresses_forced_pause_replay()
-> Result<(), Box<dyn std::error::Error>> {
    let lock = pm_rust::PmRustError::LockConflict {
        id: "sample-one".to_owned(),
    };
    let pm_rust::PmRustError::CommandRefusal {
        detail,
        context,
        exit_code,
    } = pm_rust::completed_step_failure(lock, "sample-one", "update")
    else {
        return Err("expected a partial release refusal".into());
    };
    assert_eq!(context["completed_step"], "update");
    let args = ["release", "sample-one", "--pause", "--force", "--json"].map(str::to_owned);
    let receipt = super::command_error_json(&detail, &context, &args, exit_code);
    assert_eq!(receipt["code"], "lock_conflict");
    assert_eq!(receipt["recovery"]["completed_step"], "update");
    assert_eq!(receipt["recovery"]["retry_after_ms"], 250);
    assert!(receipt["recovery"].get("suggested_retry_args").is_none());
    assert!(receipt["recovery"].get("suggested_retry").is_none());
    assert_eq!(
        receipt["examples"],
        serde_json::json!(["pm release --help"])
    );
    assert!(receipt["required"].as_str().is_some_and(|required| {
        required.contains("verify current ownership before retrying only release")
            && required.contains("If the original assignment is gone or has changed, stop.")
    }));

    let before_update = super::command_error_json(
        &detail,
        &serde_json::json!({"code":"lock_conflict"}),
        &args,
        exit_code,
    );
    assert_eq!(
        before_update["recovery"]["suggested_retry_args"],
        serde_json::json!(args)
    );

    let stale = pm_rust::PmRustError::OwnershipRefusal {
        detail: "Expired lease".to_owned(),
        context: serde_json::json!({
            "code":"stale_lock_requires_override",
            "next_steps":["pm gc --scope locks", "Remove the expired lease, then retry the same command."]
        }),
    };
    let pm_rust::PmRustError::CommandRefusal {
        detail,
        context,
        exit_code,
    } = pm_rust::completed_step_failure(stale, "sample-one", "update")
    else {
        return Err("expected partial stale-lock refusal".into());
    };
    let receipt = super::command_error_json(&detail, &context, &args, exit_code);
    assert_eq!(receipt["code"], "stale_lock_requires_override");
    assert_eq!(context["completed_step"], "update");
    assert!(receipt["recovery"].get("suggested_retry_args").is_none());
    assert!(receipt["recovery"].get("suggested_retry").is_none());
    let guidance = receipt["required"].as_str().ok_or("ownership guidance")?;
    assert!(guidance.contains("verify current ownership before retrying only release"));
    assert!(guidance.contains("If the original assignment is gone or has changed, stop."));
    let steps = receipt["next_steps"].as_array().ok_or("cleanup steps")?;
    assert!(steps.contains(&serde_json::json!("pm gc --scope locks")));
    assert!(steps.contains(&serde_json::json!(guidance)));
    assert!(!steps.iter().any(|step| {
        step.as_str()
            .unwrap_or_default()
            .contains("retry the same command")
    }));
    Ok(())
}

/// A forced start is retryable only while its claim has yet to commit.
#[test]
fn start_fence_conflict_suppresses_forced_claim_replay() -> Result<(), Box<dyn std::error::Error>> {
    let lock = pm_rust::PmRustError::LockConflict {
        id: "sample-one".to_owned(),
    };
    let pm_rust::PmRustError::CommandRefusal {
        detail,
        context,
        exit_code,
    } = pm_rust::completed_step_failure(lock, "sample-one", "claim")
    else {
        return Err("expected a partial start refusal".into());
    };
    assert_eq!(context["completed_step"], "claim");
    let args = ["start-task", "sample-one", "--force", "--json"].map(str::to_owned);
    let receipt = super::command_error_json(&detail, &context, &args, exit_code);
    assert_eq!(receipt["code"], "lock_conflict");
    assert_eq!(receipt["recovery"]["completed_step"], "claim");
    assert_eq!(receipt["recovery"]["retry_after_ms"], 250);
    assert!(receipt["recovery"].get("suggested_retry_args").is_none());
    assert!(receipt["recovery"].get("suggested_retry").is_none());
    assert_eq!(receipt["examples"], serde_json::json!(["pm update --help"]));
    assert!(receipt["required"].as_str().is_some_and(|required| {
        required.contains("verify that the original claim still holds")
            && required.contains("only the status transition")
    }));
    let before_claim = super::command_error_json(
        &detail,
        &serde_json::json!({"code":"lock_conflict"}),
        &args,
        exit_code,
    );
    assert_eq!(
        before_claim["recovery"]["suggested_retry_args"],
        serde_json::json!(args)
    );
    Ok(())
}

/// Stale-lock cleanup after close stays scoped and leads only to the release step.
fn assert_close_stale_release_recovery(
    workspace: &Workspace,
    request: &OwnershipItem,
    path: &std::path::Path,
    raw: &str,
    scoped_args: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    for created in ["2000-01-01T00:00:00.000Z", "unknown"] {
        let mut expired: serde_json::Value = serde_json::from_str(raw)?;
        expired["created_at"] = serde_json::json!(created);
        fs::write(path, expired.to_string())?;
        if created == "unknown" {
            // Without a readable date the lease expires by file age.
            fs::OpenOptions::new()
                .write(true)
                .open(path)?
                .set_modified(std::time::UNIX_EPOCH)?;
        }
        let identity = AuthorIdentity::resolve(Some("alpha"), None, &BTreeMap::new());
        let Some(pm_rust::PmRustError::CommandRefusal {
            detail,
            exit_code,
            context,
        }) = super::refusal::with_cli_tracker(
            super::Invocation::parse(scoped_args)
                .scope()
                .map(std::path::PathBuf::from),
            || super::release_after_close(workspace, request, identity),
        )
        .err()
        else {
            return Err("expected a stale-lock release refusal after close".into());
        };
        assert_eq!(context["code"], "stale_lock_requires_override");
        assert_eq!(context["completed_step"], "close");
        let payload = super::command_error_json(&detail, &context, scoped_args, exit_code);
        let payload = super::complete_refusal(&payload, scoped_args);
        let steps = payload["next_steps"].to_string();
        assert!(steps.contains("retrying only release"), "{payload}");
        assert!(steps.contains("verify current ownership"), "{payload}");
        assert!(
            steps.contains("If the original assignment is gone or has changed, stop."),
            "{payload}"
        );
        assert!(!steps.contains("retry the same command"), "{payload}");
        if created == "unknown" {
            assert!(
                steps.contains("once its owner is confirmed gone"),
                "{payload}"
            );
        } else {
            assert!(
                steps.contains("pm --pm-path .agents/pm gc --scope locks"),
                "{payload}"
            );
        }
        assert!(payload["recovery"].get("suggested_retry_args").is_none());
    }
    Ok(())
}

/// Reopening between close and release preserves the earlier snapshot in the nested receipt.
fn assert_reopened_close_receipt(
    workspace: &pm_rust::Workspace,
    foreign: &pm_rust::OwnershipItem,
    closed: &pm_rust::MutationResult,
) -> Result<(), Box<dyn std::error::Error>> {
    workspace.update(serde_json::from_value(serde_json::json!({
        "id":"sample-one", "status":"open", "author":"beta"
    }))?)?;
    let reopened = workspace.release(foreign)?;
    let composed = super::close_release_receipt(
        &closed.close_changed_fields,
        closed.close_receipt.as_ref().ok_or("close receipt")?,
        &reopened,
    );
    assert_eq!(composed["status"], "open");
    assert_eq!(composed["release"]["status"], "open");
    assert_eq!(composed["close"]["status"], "closed");
    Ok(())
}

/// Receipt conversion propagates serializer failure before attempting row indexing.
#[test]
fn round5_comment_receipt_serialization_failure_is_preserved() {
    assert!(super::indexed_comment_receipt(serde_json::to_value(SerializationFailure)).is_err());
}

/// Delimited close retries and human fallback diagnostics preserve their distinct contracts.
#[test]
fn round5_delimited_recovery_and_human_fallback() -> Result<(), Box<dyn std::error::Error>> {
    let mut delimited = serde_json::json!({"recovery":{"missing":["--reason"]}});
    super::apply_close_error_recovery(
        &mut delimited,
        &serde_json::json!({"code":"close_validation_missing_fields"}),
        &["close".to_owned(), "--".to_owned(), "sample-one".to_owned()],
    );
    assert!(
        delimited["recovery"]["suggested_retry"]
            .as_str()
            .ok_or("retry")?
            .contains("--reason \"<value>\" -- sample-one")
    );
    for (context, args, expected) in [
        (
            serde_json::json!({"code":"unknown_error"}),
            vec!["claim".to_owned()],
            "detail",
        ),
        (
            serde_json::json!({"code":"partial_failure","why":"No rollback was performed."}),
            vec!["claim".to_owned()],
            "No rollback was performed.",
        ),
        (
            serde_json::json!({"code":"close_validation_missing_fields"}),
            vec!["close".to_owned()],
            "What is required:",
        ),
    ] {
        let mut bytes = vec![];
        let source = serde_json::json!({"code":context["code"],"title":"Title","detail":"detail"});
        super::write_command_refusal_to(&mut bytes, "detail", &context, &args, &source, None)?;
        assert!(String::from_utf8(bytes)?.contains(expected));
    }
    Ok(())
}

/// A path without a tracker prints the title, the command that creates one and the JSON hint.
#[test]
fn uninitialized_tracker_refusal_names_the_next_command() -> Result<(), Box<dyn std::error::Error>>
{
    let args = ["list".to_owned()];
    let context = serde_json::json!({"code":"tracker_not_initialized"});
    for (source, expected) in [
        (
            serde_json::json!({"code":"tracker_not_initialized","title":"Title",
                "recovery":{"suggested_retry":"pm init"}}),
            "Error: Title\nRun: pm init\nUse --json for full recovery details.\n",
        ),
        (
            serde_json::json!({"code":"tracker_not_initialized"}),
            "Error: detail\nUse --json for full recovery details.\n",
        ),
    ] {
        let mut bytes = vec![];
        super::write_command_refusal_to(&mut bytes, "detail", &context, &args, &source, None)?;
        assert_eq!(String::from_utf8(bytes)?, expected);
    }
    Ok(())
}

/// A public port/path URL cannot absorb the next URL's credential span.
#[test]
fn round7_public_url_port_boundaries() {
    for separator in [" ", ",", ";"] {
        let source = format!(
            "https://public.invalid:443/p{separator}https://u:secret-password@private.invalid"
        );
        let expected =
            format!("https://public.invalid:443/p{separator}https://[redacted]@private.invalid");
        let mut payload = serde_json::json!({"detail":source});
        super::refusal::redact(&mut payload, &[]);
        assert_eq!(payload["detail"], expected);
    }
    for source in [
        "https://public.invalid:443/p",
        "https://www.npmjs.com/package/@scope/x",
    ] {
        let mut payload = serde_json::json!({"detail":source});
        super::refusal::redact(&mut payload, &[]);
        assert_eq!(payload["detail"], source);
    }
    let mut nested =
        serde_json::json!({"detail":"https://u:long-lived-secret://tail@private.invalid"});
    super::refusal::redact(&mut nested, &[]);
    assert_eq!(nested["detail"], "https://[redacted]@private.invalid");
}

/// Executable next steps inherit tracker scope even when no recovery bundle exists.
#[test]
fn round10_executable_steps_keep_tracker_scope() {
    let raw = [
        "--pm-path",
        "other tracker",
        "claim",
        "sample-own",
        "--start",
    ]
    .map(str::to_owned);
    for recovery in [
        serde_json::Value::Null,
        serde_json::json!({"normalized_args":["claim","sample-own"]}),
    ] {
        let mut payload = serde_json::json!({"next_steps":["pm update sample-own --unset blocked_by","Read the blocker first.","pm --pm-path chosen get sample-own","external get sample-own"],"recovery":recovery});
        super::preserve_refusal_scope(&mut payload, &raw);
        assert_eq!(
            payload["next_steps"],
            serde_json::json!([
                "pm --pm-path \"other tracker\" update sample-own --unset blocked_by",
                "Read the blocker first.",
                "pm --pm-path chosen get sample-own",
                "external get sample-own"
            ])
        );
    }
    let mut payload = serde_json::json!({"next_steps":["pm update sample-own --unset blocked_by"]});
    let original = payload.clone();
    super::preserve_refusal_scope(&mut payload, &["claim".to_owned()]);
    assert_eq!(payload, original);
    let mut payload = serde_json::json!({"recovery":{"normalized_args":["claim","sample-own"]}});
    super::preserve_refusal_scope(&mut payload, &raw);
    assert!(payload.get("next_steps").is_none());
    let mut payload = serde_json::json!({"next_steps":"Read the blocker","recovery":null});
    super::preserve_refusal_scope(&mut payload, &raw);
    assert_eq!(payload["next_steps"], "Read the blocker");
}

/// Positional close reasons remain lossless after the delimiter in same-command retries.
#[test]
fn round10_close_retry_preserves_delimited_reason() -> Result<(), Box<dyn std::error::Error>> {
    for reason in [
        "--timestamp=done",
        "--workspace=literal",
        "--expected",
        "ordinary reason",
    ] {
        let raw = [
            "close",
            "sample-one",
            "--validate-close",
            "strict",
            "--json",
            "--",
            reason,
        ];
        let args = super::published_read_arguments(raw);
        assert_eq!(args.last().map(String::as_str), Some(reason));
        let context = serde_json::json!({"code":"close_validation_missing_fields","recovery":{"missing":["--actual-result","--expected-result"]}});
        let payload = super::ownership_error_json("Missing evidence", &context, &args);
        if reason == "--expected" {
            // The pinned CLI withdraws a retry when positional data spells a missing evidence flag.
            assert!(payload["recovery"]["suggested_retry_args"].is_null());
            assert_eq!(
                payload["recovery"]["normalized_args"],
                serde_json::json!(args)
            );
            continue;
        }
        let retry = payload["recovery"]["suggested_retry_args"]
            .as_array()
            .ok_or("retry")?;
        let delimiter = retry
            .iter()
            .position(|arg| arg == "--")
            .ok_or("delimiter")?;
        assert_eq!(&retry[delimiter + 1..], &[serde_json::json!(reason)]);
        assert!(
            retry[..delimiter]
                .iter()
                .any(|arg| arg == "--actual-result")
        );
    }
    Ok(())
}

/// Pre-scoped advice and delimiter ambiguity preserve every supported spelling.
#[test]
fn round10_recovery_scope_and_alias_controls() {
    let raw = ["--pm-path", "selected", "claim"].map(str::to_owned);
    for flag in ["--pm-path", "--path", "--workspace"] {
        for separator in [" ", "="] {
            let command = format!("pm {flag}{separator}chosen get sample-own");
            let mut value = serde_json::json!({"next_steps":[command,7],"recovery":{"suggested_retry":command}});
            super::preserve_refusal_scope(&mut value, &raw);
            assert_eq!(value["next_steps"][0], command);
            assert_eq!(value["next_steps"][1], 7);
            assert_eq!(value["recovery"]["suggested_retry"], command);
        }
    }
    let missing = ["--expected-result", "--actual-result", "--resolution"].map(str::to_owned);
    for flag in [
        "--expected",
        "--expected_result",
        "--expected-result",
        "--actual",
        "--actual_result",
        "--actual-result",
        "--resolution",
    ] {
        assert!(!super::close_retry_unambiguous(
            &["close", "id", "--", flag].map(str::to_owned),
            &missing
        ));
        assert!(super::close_retry_unambiguous(
            &["close", "id", flag].map(str::to_owned),
            &missing
        ));
    }
    assert!(super::close_retry_unambiguous(
        &["close", "id", "--", "ordinary reason"].map(str::to_owned),
        &missing
    ));
}

/// A delimited scope-shaped reason cannot override bootstrap scope or output controls.
#[test]
fn round11_bootstrap_scope_ignores_command_data() -> Result<(), Box<dyn std::error::Error>> {
    for flag in ["--pm-path", "--path", "--workspace"] {
        for reason in [
            "--pm-path=literal",
            "--workspace=literal",
            "--json",
            "--output-format=json",
            "--author=literal",
        ] {
            let raw = [
                flag,
                "selected",
                "close",
                "sample-one",
                "--validate-close",
                "strict",
                "--json",
                "--",
                reason,
            ]
            .map(str::to_owned);
            let args = super::published_read_arguments(&raw);
            let context = serde_json::json!({"code":"close_validation_missing_fields","recovery":{"missing":["--actual-result","--expected-result"]}});
            let mut payload = super::ownership_error_json("Missing evidence", &context, &args);
            super::preserve_refusal_scope(&mut payload, &raw);
            for key in ["normalized_args", "suggested_retry_args"] {
                let values = payload["recovery"][key]
                    .as_array()
                    .ok_or("recovery argv missing")?;
                assert_eq!(
                    &values[..2],
                    &[
                        serde_json::json!("--pm-path"),
                        serde_json::json!("selected")
                    ]
                );
                assert_eq!(values.last(), Some(&serde_json::json!(reason)));
            }
            for key in ["attempted_command", "suggested_retry"] {
                assert!(
                    payload["recovery"][key]
                        .as_str()
                        .unwrap_or_default()
                        .starts_with("pm --pm-path selected close ")
                );
            }
        }
    }
    Ok(())
}

/// Declared values and delimited positionals cannot supply format, author or workspace controls.
#[test]
fn round11_option_values_never_become_controls() {
    for raw in [
        vec!["close", "sample-one", "--", "--json"],
        vec!["close", "sample-one", "--completed-at", "--json"],
        vec!["deps", "sample-one", "--", "--output-format=json"],
    ] {
        assert!(!super::json_requested(
            &raw.into_iter().map(str::to_owned).collect::<Vec<_>>()
        ));
    }
    let raw = [
        "close",
        "sample-one",
        "--message",
        "literal --pm-path=wrong --json --author=wrong",
        "--",
        "--pm-path=reason",
    ]
    .map(str::to_owned);
    assert!(super::invocation_scope(&raw).is_empty());
    assert_eq!(super::published_read_arguments(&raw), raw);
    for value in [
        "--workspace=literal",
        "--pm-path=literal",
        "--timestamp=literal",
        "--expected",
        "--actual",
        "--json",
        "--output-format=json",
        "--author=literal",
    ] {
        let raw = ["close", "sample-one", "--completed-at", value].map(str::to_owned);
        assert_eq!(super::published_read_arguments(&raw), raw);
        assert!(!super::json_requested(&raw));
        assert!(super::invocation_scope(&raw).is_empty());
    }

    assert_eq!(
        super::invocation_scope(&["--workspace", "-", "close"].map(str::to_owned)),
        ["--pm-path", "-"]
    );
    let bare = ["pm-rust", "item"].map(std::ffi::OsString::from).to_vec();
    assert_eq!(super::native_arguments(bare.clone()), bare);
    assert!(!super::json_requested(&["search", "-"].map(str::to_owned)));
    for control in ["--author", "--json", "--output-format"] {
        let args = ["deps", "sample-one", "--bogus", control, "value"].map(str::to_owned);
        let refusal = super::command_refusal_detail("--bogus requires a value", &args, 2);
        assert!(refusal.get("rejected_value").is_none());
    }
    let args = ["context", "--limit", "--json"].map(str::to_owned);
    assert_eq!(
        super::command_refusal_detail("--limit must be a number", &args, 2)["rejected_value"],
        "--json"
    );

    for command in [
        "pm --pm-path - close sample-one",
        "pm --workspace \"chosen tracker\" close sample-one",
        "pm --path=chosen close sample-one",
    ] {
        assert!(
            super::scope_recovery_command(
                command,
                &["--pm-path".to_owned(), "selected".to_owned()]
            )
            .is_none()
        );
    }

    for path in ["--json", "--author=literal", "--"] {
        let raw = [format!("--workspace={path}"), "close".to_owned()];
        let scope = super::invocation_scope(&raw);
        assert_eq!(scope, [format!("--pm-path={path}")]);
        assert_eq!(super::Invocation::parse(&scope).scope(), Some(path));
        assert!(!super::json_requested(&scope));
    }
}

/// A hyphen-permitting value consumes the delimiter token before output controls.
#[test]
fn round12_hyphen_value_delimiter() {
    let args: Vec<String> = ["context", "--limit", "--", "--json"]
        .map(str::to_owned)
        .to_vec();
    let parsed = crate::Invocation::parse(&args);
    assert_eq!(parsed.options[0].value, Some("--"));
    assert!(super::json_requested(&args));
    let positional: Vec<String> = ["close", "sample-one", "--", "--json"]
        .map(str::to_owned)
        .to_vec();
    assert!(!super::json_requested(&positional));
}

/// Note operands preserve output controls and recognized flags in the original invocation.
#[test]
fn collection_note_argv_boundaries() {
    for next in [
        "--",
        "--output-format",
        "--json",
        "--pm-path",
        "--author=fixture",
        "-m",
    ] {
        let args = ["files", "sample-one", "--note", next].map(str::to_owned);
        let detail = super::Invocation::parse(&args);
        assert_eq!(detail.options[0].name, "note");
        assert_eq!(detail.options[0].value, None, "{next}");
        let native = ["pm-rust", "files", "sample-one", "--note", next]
            .map(std::ffi::OsString::from)
            .to_vec();
        assert_eq!(super::native_arguments(native.clone()), native);
    }
    let plain = ["pm-rust", "files", "sample-one", "--note", "plain"]
        .map(std::ffi::OsString::from)
        .to_vec();
    assert_eq!(super::native_arguments(plain.clone()), plain);
    for next in ["-draft", "--unknown-note", "-"] {
        let args = ["files", "sample-one", "--note", next, "--json"].map(str::to_owned);
        let detail = super::Invocation::parse(&args);
        assert_eq!(detail.options[0].value, Some(next));
        assert!(super::json_requested(&args));
        let native = std::iter::once("pm-rust".into())
            .chain(args.into_iter().map(std::ffi::OsString::from))
            .collect();
        assert_eq!(
            super::native_arguments(native),
            [
                "pm-rust",
                "files",
                "sample-one",
                &format!("--note={next}"),
                "--json"
            ]
            .map(std::ffi::OsString::from)
        );
    }
}

/// Refusal output uses the effective final format, with aliases and values kept separate.
#[test]
fn round14_last_output_format_controls_refusal() {
    for (formats, expected) in [(["toon", "json"], true), (["json", "toon"], false)] {
        let args = [
            "deps",
            "sample-cli",
            "--output-format",
            formats[0],
            "--output-format",
            formats[1],
            "--format",
            "bogus",
        ]
        .map(str::to_owned);
        assert_eq!(super::json_requested(&args), expected);
    }
}

/// Scope and ambiguity advice preserve the same concrete argv through a real shell.
#[cfg(unix)]
#[test]
fn round15_scoped_advice_shell_round_trip() -> Result<(), Box<dyn std::error::Error>> {
    use advice_corpus as corpus;
    for value in corpus::VALUES {
        let scope = ["--pm-path".to_owned(), (*value).to_owned()];
        let base = pm_rust::render_pm_command(["get", value]);
        let scoped = super::scope_recovery_command(&base, &scope).ok_or("scope")?;
        if value.chars().any(char::is_control) {
            assert!(!scoped.starts_with("pm "));
            assert!(!scoped.contains(value));
        } else {
            corpus::assert_shell_args(&scoped, &["pm", "--pm-path", value, "get", value])?;
        }
        let error = super::validate_claim_target(Some(value), true, false, false);
        let Err(pm_rust::PmRustError::CommandRefusal { context, .. }) = error else {
            return Err("claim refusal".into());
        };
        let command = context["next_steps"][0]
            .as_str()
            .ok_or("step")?
            .strip_prefix("Retry as ")
            .ok_or("prefix")?
            .strip_suffix(" to claim that item, or drop the id to select with --next.")
            .ok_or("suffix")?;
        corpus::assert_shell_args(command, &["pm", "claim", value])?;
    }
    let scoped = super::scope_recovery_command(
        "pm get sample-missing;id",
        &["--pm-path".to_owned(), "selected".to_owned()],
    )
    .ok_or("legacy scope")?;
    assert!(
        !scoped.starts_with("pm "),
        "unparsed shell syntax must withhold execution advice"
    );
    Ok(())
}

/// Placeholder-looking query text is data, never a second interpolation pass.
#[cfg(unix)]
#[test]
fn round15_search_advice_does_not_reinterpolate() -> Result<(), Box<dyn std::error::Error>> {
    use advice_corpus as corpus;
    let query = "term\"<query>$(printf INJECTED)";
    let domain = "Task;printf INJECTED";
    let args = ["search", query, "--type", "bad"].map(str::to_owned);
    let context =
        serde_json::json!({"code":"invalid_argument_value","recovery":{"allowed_values":[domain]}});
    let result = super::complete_refusal(
        &super::search_error_json("Invalid type", &context, &args, 2),
        &args,
    );
    corpus::assert_shell_args(
        result["examples"][0].as_str().ok_or("corrected example")?,
        &["pm", "search", query, "--type", domain],
    )?;
    Ok(())
}

/// Unsafe or malformed generic examples are withheld; unrelated examples remain data.
#[test]
fn round15_search_template_boundaries() {
    let args = ["search", "ordinary"].map(str::to_owned);
    let mut payload =
        serde_json::json!({"examples":[null,"keep this","pm search <query> --type \"unclosed"]});
    super::instantiate_search_examples(&mut payload, &args);
    assert_eq!(payload["examples"][0], serde_json::Value::Null);
    assert_eq!(payload["examples"][1], "keep this");
    assert!(
        !payload["examples"][2]
            .as_str()
            .unwrap_or_default()
            .starts_with("pm ")
    );
    let before = payload.clone();
    super::instantiate_search_examples(&mut payload, &[]);
    assert_eq!(payload, before);
}

/// Unclosed advice quotes withhold execution on Windows as well as Unix.
#[test]
fn round19_unclosed_recovery_advice_is_not_executable() {
    let scope = ["--pm-path".to_owned(), "selected".to_owned()];
    assert_eq!(
        super::scope_recovery_command("pm get \"unclosed", &scope),
        Some(
            "Recovery advice could not be decoded safely; inspect command help before retrying."
                .to_owned()
        )
    );
    let valid = super::scope_recovery_command("pm get sample-one", &scope);
    assert_eq!(
        valid,
        Some("pm --pm-path selected get sample-one".to_owned())
    );
}

/// Admission handles both explicit spellings and projects a rejected environment identity safely.
#[test]
fn identity_refusal_keeps_explicit_and_environment_sources_distinct()
-> Result<(), Box<dyn std::error::Error>> {
    let identity = "https://fixture:synthetic-secret@example.invalid";
    let directory = tempfile::tempdir()?;
    let root = directory.path().join(".agents/pm");
    fs::create_dir_all(&root)?;
    fs::write(root.join("settings.json"), "{}")?;
    let workspace = pm_rust::Workspace::discover(directory.path())?;
    let ownership = super::ownership_request(
        &workspace,
        super::OwnershipArgs {
            id: Some("sample-one".to_owned()),
            author: Some(identity.to_owned()),
            timestamp: None,
            message: None,
            force: false,
            json: true,
        },
        false,
    );
    let collection = super::run_collection_with_cwd(
        &workspace,
        "files",
        super::CollectionArgs {
            id: "sample-one".to_owned(),
            author: Some(identity.to_owned()),
            add: vec!["example.rs".into()],
            ..super::CollectionArgs::default()
        },
        Ok(directory.path().to_owned()),
    );
    for error in [ownership.err(), collection.err()] {
        let error = error.ok_or("expected credential refusal")?;
        assert!(matches!(
            error.downcast_ref::<pm_rust::PmRustError>(),
            Some(pm_rust::PmRustError::IdentityCredentials {
                identity_source: "--author"
            })
        ));
        assert!(!error.to_string().contains("synthetic-secret"));
    }
    assert_eq!(fs::read_dir(&root)?.count(), 1);
    for (source, arguments) in [
        (
            "--author",
            vec![
                "claim".to_owned(),
                "sample-one".to_owned(),
                format!("--author={identity}"),
                "--json".to_owned(),
            ],
        ),
        (
            "PM_AUTHOR",
            vec![
                "claim".to_owned(),
                "sample-one".to_owned(),
                "--json".to_owned(),
            ],
        ),
    ] {
        let mut output = Vec::new();
        super::write_identity_refusal(
            &mut output,
            source,
            "Identity contains URL credentials",
            &arguments,
            &super::raw_invocation(),
            std::path::Path::new("."),
        )?;
        let receipt: serde_json::Value = serde_json::from_slice(&output)?;
        assert_eq!(
            receipt["flag"].as_str(),
            (source == "--author").then_some(source)
        );
        assert_eq!(
            receipt["refusal"]["surface"],
            if source == "--author" {
                source
            } else {
                "claim"
            }
        );
        assert!(!String::from_utf8(output)?.contains("synthetic-secret"));
    }
    Ok(())
}

/// Warning-bearing generic refusals preserve main's userinfo projection in every encoding.
#[test]
fn review154_generic_warning_refusals_redact_userinfo() -> Result<(), Box<dyn std::error::Error>> {
    let error = std::io::Error::other(
        "fixture failure https://fixture-user:fixture-secret@example.invalid/path",
    );
    for json in [false, true] {
        let mut bytes = Vec::new();
        super::write_runtime_error_to(&mut bytes, &error, Some("settings warning"), json)?;
        let text = String::from_utf8(bytes)?;
        assert!(
            !text.contains("fixture-user") && !text.contains("fixture-secret"),
            "review154: generic warning diagnostics retain main userinfo redaction"
        );
    }
    Ok(())
}

/// Shared enum recovery rewrites only an unambiguous single option operand.
#[test]
fn enum_recovery_preserves_structured_values_and_prefers_requested_json() {
    for (invocation, surface, allowed, retry) in [
        (
            &["deps", "sample-one", "--format", "bad", "--json"][..],
            "--format",
            &["markdown", "json"][..],
            Some("pm deps sample-one --format json --json"),
        ),
        (
            &["deps", "sample-one", "--format", "bad"][..],
            "--format",
            &["markdown", "json"][..],
            Some("pm deps sample-one --format markdown"),
        ),
        (
            &["deps", "sample-one", "--format", "bad", "--json"][..],
            "--format",
            &["markdown"][..],
            Some("pm deps sample-one --format markdown --json"),
        ),
        (
            &["search", "word", "--type", "Task,Note"][..],
            "--type",
            &["Task"][..],
            None,
        ),
        (
            &["search", "word", "--type", "Task"][..],
            "--type",
            &["Task"][..],
            None,
        ),
        (
            &["context", "--limit", "-1"][..],
            "--limit",
            &["0"][..],
            None,
        ),
    ] {
        let mut payload = serde_json::json!({
            "code":"invalid_argument_value", "refusal":{"surface":surface},
            "recovery":{"normalized_args":invocation,"allowed_values":allowed},
            "examples":["pm contracts --command <command> --flags-only --json"]
        });
        super::bind_recovery_examples(&mut payload);
        let command = invocation[0];
        let help = format!("pm {command} --help");
        let contracts = format!("pm contracts --command {command} --flags-only --json");
        let expected = retry.map_or_else(
            || serde_json::json!([help, contracts]),
            |retry| serde_json::json!([retry, help]),
        );
        assert_eq!(payload["examples"], expected, "{invocation:?}");
    }
}

/// Unsafe configured names never become search operands, even in an empty usable domain.
#[test]
fn enum_recovery_needs_a_replayable_replacement() {
    let invalid = [
        None,
        Some(""),
        Some(" leading"),
        Some("trailing "),
        Some("-flag"),
        Some("a=b"),
        Some("a,b"),
        Some("a:b"),
        Some("a\nb"),
        Some("a\rb"),
    ];
    for safe in [None, Some("A custom type")] {
        let mut allowed: Vec<_> = invalid
            .into_iter()
            .map(|value| serde_json::json!(value))
            .collect();
        if let Some(safe) = safe {
            allowed.extend([serde_json::json!(safe), serde_json::json!("json")]);
        }
        let mut payload = serde_json::json!({
            "code":"invalid_argument_value", "refusal":{"surface":"--type"},
            "recovery":{"normalized_args":["search","word","--type","bad","--json"],"allowed_values":allowed},
            "examples":["pm contracts --command <command> --flags-only --json"]
        });
        super::bind_recovery_examples(&mut payload);
        let expected = safe.map_or_else(
            || {
                serde_json::json!([
                    "pm search --help",
                    "pm contracts --command search --flags-only --json"
                ])
            },
            |value| {
                serde_json::json!([
                    pm_rust::render_pm_command(["search", "word", "--type", value, "--json"]),
                    "pm search --help"
                ])
            },
        );
        assert_eq!(payload["examples"], expected);
    }
}

/// An actual native context refusal offers help rather than guessing between repeated operands.
#[test]
fn repeated_context_recovery_follows_the_sdk_refusal() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().join(".agents/pm");
    fs::create_dir_all(&root)?;
    fs::write(root.join("settings.json"), "{}")?;
    let workspace = pm_rust::Workspace::discover(directory.path())?;
    let options = pm_rust::ContextOptions {
        sections: vec!["invalid".to_owned(), "activity".to_owned()],
        ..pm_rust::ContextOptions::default()
    };
    let error = workspace
        .context(&options, "2026-01-02T00:00:00Z")
        .err()
        .ok_or("repeated sections should refuse")?;
    let pm_rust::PmRustError::CommandRefusal {
        detail,
        context,
        exit_code,
    } = error
    else {
        return Err("wrong context refusal".into());
    };
    let args = [
        "context",
        "--section=invalid",
        "--section=activity",
        "--json",
    ]
    .map(str::to_owned);
    let source = super::orientation_error_json(&detail, &context, &args, exit_code);
    let mut rendered = Vec::new();
    super::write_command_refusal_to(&mut rendered, &detail, &context, &args, &source, None)?;
    let payload: serde_json::Value = serde_json::from_slice(&rendered)?;
    assert_eq!(
        payload["examples"],
        serde_json::json!([
            "pm context --help",
            "pm contracts --command context --flags-only --json"
        ])
    );
    Ok(())
}

/// Scoped examples and fallback commands cannot silently drop or escape a tracker path.
#[test]
fn close_scoped_recovery_examples_require_exact_scope() -> Result<(), Box<dyn std::error::Error>> {
    for path in ["some tracker", "line\nbreak"] {
        let raw = ["--pm-path", path, "close", "sample-one"].map(str::to_owned);
        let mut duplicate = serde_json::json!({"code":"duplicate_target_missing",
            "examples":["pm close sample-one --duplicate-of sample-two"]});
        super::preserve_refusal_scope(&mut duplicate, &raw);
        let mut strict = serde_json::json!({"code":"close_validation_missing_fields",
            "recovery":{"next_best_command":"pm update sample-one --resolution value"}});
        super::preserve_refusal_scope(&mut strict, &raw);
        if path.contains('\n') {
            assert_eq!(
                super::scope_recovery_command(
                    "pm history sample-one --limit 5",
                    &super::invocation_scope(&raw)
                )
                .as_deref(),
                Some("Run history with --limit on the same tracker using the original operands.")
            );
            assert_eq!(duplicate["examples"], serde_json::json!([]));
            let completed =
                super::complete_scoped_refusal(&duplicate, &raw, Some(std::path::Path::new(path)));
            assert_eq!(
                completed["next_steps"],
                serde_json::json!([
                    "Locate the canonical item on the same tracker, then repeat close with --duplicate-of set to its ID."
                ])
            );
            assert!(strict["recovery"].get("next_best_command").is_none());
        } else {
            for (field, verb) in [
                (&duplicate["examples"][0], "close"),
                (&strict["recovery"]["next_best_command"], "update"),
            ] {
                let args =
                    pm_rust::parse_command_args(field.as_str().ok_or("command")?).ok_or("argv")?;
                assert_eq!(args[..4], ["pm", "--pm-path", path, verb]);
            }
        }
    }
    Ok(())
}

/// Revision advice preserves a tracker operand that needs shell quoting.
#[test]
fn scoped_revision_refusal_retains_exact_tracker() -> Result<(), Box<dyn std::error::Error>> {
    let path = "selected tracker";
    let raw = ["--pm-path", path, "update", "sample-one", "--json"].map(str::to_owned);
    let source = serde_json::json!({
        "code":"item_revision_conflict", "item_id":"sample-one", "current_revision":"recorded-hash"
    });
    let receipt = super::complete_scoped_refusal(&source, &raw, Some(std::path::Path::new(path)));
    let command = receipt["examples"][0]
        .as_str()
        .ok_or("scoped inspection command")?;
    assert_eq!(
        pm_rust::parse_recovery_command(command).ok_or("inspection argv")?,
        [
            "pm",
            "--pm-path",
            path,
            "get",
            "sample-one",
            "--fields",
            "item_hash",
            "--json"
        ]
    );
    assert_eq!(receipt["current_revision"], "recorded-hash");
    Ok(())
}

/// A real close refusal renders exact argv from a newline tracker with one retry hint.
#[cfg(target_os = "linux")]
#[test]
fn scoped_close_refusals_keep_argv_and_readable_evidence() -> Result<(), Box<dyn std::error::Error>>
{
    use serde_json::json;

    let directory = tempfile::tempdir()?;
    let tracker = directory.path().join("line\nbreak/.agents/pm");
    fs::create_dir_all(&tracker)?;
    fs::write(
        tracker.join("settings.json"),
        r#"{"id_prefix":"sample-","item_format":"toon"}"#,
    )?;
    let workspace = pm_rust::Workspace::discover(&tracker)?;
    workspace.create(serde_json::from_value(json!({
        "id":"sample-one", "title":"Close fixture", "type":"Task", "author":"fixture"
    }))?)?;
    let mut close: pm_rust::CloseItem = serde_json::from_value(json!({
        "id":"sample-one","reason":"Done","author":"fixture","validate_close":"strict"
    }))?;
    let raw = [
        "--pm-path",
        tracker.to_str().ok_or("tracker path")?,
        "close",
        "sample-one",
        "--validate-close",
        "strict",
        "Done",
    ]
    .map(str::to_owned);
    let args = super::published_read_arguments(&raw);
    let Err(pm_rust::PmRustError::CommandRefusal {
        detail,
        context,
        exit_code,
    }) = workspace.close(close.clone())
    else {
        return Err("expected strict close refusal".into());
    };
    assert_eq!(context["code"], "close_validation_missing_fields");
    let source = super::command_error_json(&detail, &context, &args, exit_code);
    let mut scoped = source.clone();
    super::preserve_refusal_scope(&mut scoped, &raw);
    let complete = super::complete_refusal(&source, &raw);
    for payload in [&scoped, &complete] {
        assert!(payload["recovery"].get("suggested_retry").is_none());
        assert_eq!(
            payload["recovery"]["suggested_retry_args"][1],
            tracker.to_str().ok_or("tracker path")?
        );
        let mut output = Vec::new();
        super::write_cursor_refusal_to(&mut output, payload)?;
        let text = String::from_utf8(output)?;
        assert_eq!(
            text.matches("recovery.suggested_retry_args").count(),
            1,
            "{text}"
        );
        assert!(text.contains("missing: --resolution"));
    }

    close.fields.validate_close = Some("off".to_owned());
    workspace.close(close.clone())?;
    let Err(pm_rust::PmRustError::CommandRefusal {
        detail,
        context,
        exit_code,
    }) = workspace.close(close)
    else {
        return Err("expected terminal close refusal".into());
    };
    assert_eq!(exit_code, 4);
    let args = ["close", "sample-one", "--validate-close", "off", "Done"].map(str::to_owned);
    let payload = super::command_error_json(&detail, &context, &args, exit_code);
    let mut output = Vec::new();
    super::write_command_refusal_to(&mut output, &detail, &context, &args, &payload, None)?;
    let text = String::from_utf8(output)?;
    assert!(text.contains("already terminal"));
    assert!(text.contains("provided_fields: --validate-close"));
    assert!(text.contains("missing: --resolution"));
    Ok(())
}

/// Number and order diagnostics carry only operands present in the recorded invocation.
#[test]
fn history_recovery_tracks_present_scalar_operands() {
    let context = serde_json::json!({"code":"invalid_argument_value"});
    for (tail, detail, expected) in [
        (
            Some("--limit=bad"),
            "--limit must be a non-negative number",
            serde_json::json!({"surface":"--limit","rejected_value":"bad","exit_code":2}),
        ),
        (
            Some("--order=first"),
            "--order must be oldest_first or newest_first",
            serde_json::json!({"surface":"--order","rejected_value":"first","exit_code":2}),
        ),
        (
            None,
            "--limit must be a non-negative number",
            serde_json::json!({"surface":"history","exit_code":2}),
        ),
        (
            Some("--format=invalid"),
            "History --format must be one of json|toon",
            serde_json::json!({"surface":"history","legal_domain":["json","toon"],"exit_code":2}),
        ),
    ] {
        let args = ["history", "sample-a"]
            .into_iter()
            .chain(tail)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let payload = super::orientation_error_json(detail, &context, &args, 2);
        assert_eq!(payload["refusal"], expected);
    }
}

/// The readable refusals of an update name what to repeat: the whole update that would close
/// the item, an allowed status, or an id that exists.
#[test]
fn update_refusals_are_readable_and_keep_their_recovery() -> Result<(), Box<dyn std::error::Error>>
{
    for (status, detail, context, expected) in [
        (
            "closed",
            "Cannot close item sample-one: missing resolution (--resolution).",
            serde_json::json!({"code":"close_validation_missing_fields","recovery":{"missing":["--resolution"]}}),
            "missing: --resolution",
        ),
        (
            "closed",
            "Cannot close item sample-one: active child items remain open (sample-two).",
            serde_json::json!({"code":"close_validation_active_children","recovery":{"next_best_command":"pm list --parent sample-one"}}),
            "next_best_command: pm list --parent sample-one",
        ),
        (
            "closd",
            "Invalid status value \"closd\". Allowed: open, closed",
            serde_json::json!({"code":"invalid_argument_value","flag":"--status","value":"closd","title":"Invalid argument value","examples":["pm update --help"],"next_steps":["Allowed values: open|closed"],"recovery":{"allowed_values":["open","closed"]}}),
            "allowed_values: open, closed",
        ),
        (
            "open",
            "Item sample-one not found",
            serde_json::json!({}),
            "Item ID not found",
        ),
    ] {
        let args = ["update", "sample-one", "--status", status].map(str::to_owned);
        let payload = super::command_error_json(detail, &context, &args, 2);
        let mut output = Vec::new();
        super::write_command_refusal_to(&mut output, detail, &context, &args, &payload, None)?;
        let output = String::from_utf8(output)?;
        assert!(output.starts_with("Error: "), "{output}");
        assert!(output.contains(expected), "{output}");
    }
    Ok(())
}
