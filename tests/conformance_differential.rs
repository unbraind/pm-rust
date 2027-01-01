//! Live differential conformance against the published Node `pm` CLI.
//!
//! The suite drives the real published CLI and the native Rust binary over two
//! identical fixture workspaces with identical inputs, then asserts the stored
//! `.toon` items and `.jsonl` history streams are byte-for-byte identical after
//! every operation. The published CLI executes inside its own reproducible
//! workspace-recipe facility (fixed clock, zero tick) with the wall-clock
//! `Date` pinned to the same instant, so every timestamp it writes is
//! deterministic and matchable by the native binary's explicit `--timestamp`.
//!
//! When no Node `pm` installation can be located the suite prints an explicit
//! skip notice and passes; it never simulates the published side.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

const CLOCK: &str = "2026-08-22T10:00:00.000Z";

#[path = "support/published_cli.rs"]
mod published_cli;

use published_cli::published_cli_or_skip;

#[path = "support/mutation_differential.rs"]
mod mutation_differential;
use mutation_differential::{copy_directory, run_minimal, write_driver};

/// Both writers reject incomplete tails and separate an intact final object before appending.
#[test]
#[allow(
    clippy::too_many_lines,
    reason = "Keep both real CLI runs and their shared fixture together"
)]
fn mutation_preserves_and_checks_unterminated_history() -> Result<(), Box<dyn std::error::Error>> {
    let Some(published) = published_cli_or_skip("Mutation history tail") else {
        return Ok(());
    };
    let seed = tempfile::tempdir()?;
    let driver_dir = tempfile::tempdir()?;
    let driver = write_driver(driver_dir.path(), &published)?;
    let node =
        PathBuf::from(std::env::var("PM_NODE_INTERPRETER").unwrap_or_else(|_| "node".to_owned()));
    for args in [
        vec!["init", "sample-", "--defaults"],
        vec![
            "create",
            "Task",
            "History fixture",
            "--id",
            "sample-tail",
            "--author",
            "alpha",
        ],
    ] {
        let mut command = vec![driver.to_string_lossy().into_owned()];
        command.extend(args.into_iter().map(str::to_owned));
        let output = run_minimal(&node, &command, seed.path())?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let history = ".agents/pm/history/sample-tail.jsonl";
    let item = ".agents/pm/tasks/sample-tail.toon";
    let original_history = fs::read(seed.path().join(history))?;
    let original_item = fs::read(seed.path().join(item))?;
    let unterminated = original_history
        .strip_suffix(b"\n")
        .ok_or("seed history is not terminated")?;
    for (tail, expected_exit) in [
        (b"".as_slice(), 0),
        (b"{\"op\":".as_slice(), 1),
        (b"[]".as_slice(), 1),
    ] {
        let oracle = tempfile::tempdir()?;
        let native = tempfile::tempdir()?;
        for root in [&oracle, &native] {
            copy_directory(&seed.path().join(".agents"), &root.path().join(".agents"))?;
            let mut bytes = if tail.is_empty() {
                unterminated.to_vec()
            } else {
                original_history.clone()
            };
            bytes.extend_from_slice(tail);
            fs::write(root.path().join(history), bytes)?;
        }
        let args = [
            "update",
            "sample-tail",
            "--title",
            "Updated history fixture",
            "--author",
            "alpha",
        ];
        let mut oracle_args = vec![driver.to_string_lossy().into_owned()];
        oracle_args.extend(args.map(str::to_owned));
        oracle_args.push("--json".to_owned());
        let expected = run_minimal(&node, &oracle_args, oracle.path())?;
        let mut command = Command::new(env!("CARGO_BIN_EXE_pm-rust"));
        mutation_differential::isolate_environment(&mut command);
        let actual = command
            .current_dir(native.path())
            .args(args)
            .args(["--timestamp", CLOCK])
            .output()?;
        assert_eq!(
            expected.status.code(),
            Some(expected_exit),
            "{}",
            String::from_utf8_lossy(&expected.stderr)
        );
        assert_eq!(
            actual.status.code(),
            expected.status.code(),
            "{}",
            String::from_utf8_lossy(&actual.stderr)
        );
        let expected_history = fs::read(oracle.path().join(history))?;
        assert_eq!(fs::read(native.path().join(history))?, expected_history);
        assert_eq!(
            fs::read(native.path().join(item))?,
            fs::read(oracle.path().join(item))?
        );
        if expected_exit == 0 {
            assert!(expected_history.starts_with(&original_history));
        } else {
            assert_eq!(fs::read(oracle.path().join(item))?, original_item);
            assert_eq!(
                expected_history,
                [original_history.as_slice(), tail].concat()
            );
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&expected.stderr)?["code"],
                "history_tail_incomplete"
            );
            let actual: serde_json::Value = serde_json::from_slice(&actual.stderr)?;
            let expected: serde_json::Value = serde_json::from_slice(&expected.stderr)?;
            assert_eq!(actual["code"], expected["code"]);
            assert_eq!(actual["detail"], expected["detail"]);
            assert_eq!(actual["next_steps"], expected["next_steps"]);
        }
    }
    Ok(())
}

/// One recorded operation executed identically on both implementations.
struct Step {
    /// Human-readable label used in failure messages.
    label: &'static str,
    /// Arguments passed to the native binary after its workspace flag.
    native: &'static [&'static str],
    /// Arguments passed to the published Node CLI.
    node: &'static [&'static str],
}

/// Returns the full recorded mutation sequence exercised on both sides.
#[allow(clippy::too_many_lines)]
fn steps() -> Vec<Step> {
    vec![
        Step {
            label: "create",
            native: &[
                "create",
                "--id",
                "sample-diff",
                "--title",
                "Conformance item",
                "--type",
                "Task",
                "--author",
                "fixture-agent",
                "--description",
                "First desc",
                "--tags",
                "alpha,beta",
                "--body",
                "Original body",
            ],
            node: &[
                "create",
                "--id",
                "sample-diff",
                "--title",
                "Conformance item",
                "--type",
                "Task",
                "--author",
                "fixture-agent",
                "--description",
                "First desc",
                "--tags",
                "alpha,beta",
                "--body",
                "Original body",
            ],
        },
        Step {
            label: "update title and priority",
            native: &[
                "update",
                "sample-diff",
                "--title",
                "Renamed item",
                "--priority",
                "3",
                "--message",
                "rename and reprioritize",
                "--author",
                "fixture-agent",
            ],
            node: &[
                "update",
                "sample-diff",
                "--title",
                "Renamed item",
                "--priority",
                "3",
                "--message",
                "rename and reprioritize",
                "--author",
                "fixture-agent",
            ],
        },
        Step {
            label: "comment append",
            native: &[
                "comment",
                "sample-diff",
                "First native note",
                "--message",
                "note recorded",
                "--author",
                "fixture-agent",
            ],
            node: &[
                "comments",
                "sample-diff",
                "First native note",
                "--message",
                "note recorded",
                "--author",
                "fixture-agent",
            ],
        },
        Step {
            label: "status transition",
            native: &[
                "update",
                "sample-diff",
                "--status",
                "in_progress",
                "--author",
                "fixture-agent",
            ],
            node: &[
                "update",
                "sample-diff",
                "--status",
                "in_progress",
                "--author",
                "fixture-agent",
            ],
        },
        Step {
            label: "close",
            native: &[
                "close",
                "sample-diff",
                "--reason",
                "conformance complete",
                "--author",
                "fixture-agent",
            ],
            node: &[
                "close",
                "sample-diff",
                "--reason",
                "conformance complete",
                "--author",
                "fixture-agent",
            ],
        },
    ]
}

#[test]
/// Proves the native binary matches the live published CLI byte for byte.
fn rust_and_published_cli_produce_identical_bytes_over_the_same_sequence()
-> Result<(), Box<dyn std::error::Error>> {
    compare_sequence(&steps())
}

#[test]
/// Numeric-looking strings retain published quoting, values and history hashes.
///
/// Leading zeros require quotes even though the v4.1 decoder returns strings;
/// trailing-dot strings are unquoted. Exercise scalar, array and tabular cells
/// through real mutations, comparing every stored byte after every operation.
fn numeric_string_quoting_matches_published_item_and_history_bytes()
-> Result<(), Box<dyn std::error::Error>> {
    let create = &[
        "create",
        "--id",
        "sample-diff",
        "--title",
        "Conformance item",
        "--description",
        "First desc",
        "--body",
        "Original body",
        "--type",
        "Task",
        "--tags",
        "05,00,0.,1.,1e2,true,null,plain",
        "--author",
        "fixture-agent",
    ];
    let mut sequence = vec![Step {
        label: "numeric-looking tag creation",
        native: create,
        node: create,
    }];
    for (label, arguments) in [
        (
            "numeric-looking metadata",
            &[
                "update",
                "sample-diff",
                "--title",
                "05",
                "--description",
                "00",
                "--body",
                "0.",
                "--author",
                "fixture-agent",
            ][..],
        ),
        (
            "numeric-looking tabular comment",
            &["comment", "sample-diff", "05", "--author", "0."][..],
        ),
    ] {
        sequence.push(Step {
            label,
            native: arguments,
            node: arguments,
        });
    }
    let arguments = &[
        "update",
        "sample-diff",
        "--title",
        "+1",
        "--description=-0",
        "--body",
        ".5",
        "--author",
        "fixture-agent",
    ];
    sequence.push(Step {
        label: "signed numeric-looking scalars",
        native: arguments,
        node: arguments,
    });
    compare_sequence(&sequence)
}

/// Executes an unchanged published/native sequence against cloned fixture data.
fn compare_sequence(sequence: &[Step]) -> Result<(), Box<dyn std::error::Error>> {
    let Some(published) = published_cli_or_skip("The differential conformance suite") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = write_driver(scratch.path(), &published)?;

    let node_workspace = tempfile::tempdir()?;
    let interpreter =
        PathBuf::from(std::env::var("PM_NODE_INTERPRETER").unwrap_or_else(|_| "node".to_owned()));
    let initialized = run_minimal(
        &interpreter,
        &[
            driver.to_string_lossy().into_owned(),
            "init".to_owned(),
            "sample-".to_owned(),
            "--defaults".to_owned(),
        ],
        node_workspace.path(),
    )?;
    assert!(
        initialized.status.success(),
        "published pm init failed: {}",
        String::from_utf8_lossy(&initialized.stderr)
    );
    let rust_workspace = tempfile::tempdir()?;
    copy_directory(
        &node_workspace.path().join(".agents"),
        &rust_workspace.path().join(".agents"),
    )?;

    for step in sequence {
        let mut node_arguments: Vec<String> = vec![driver.to_string_lossy().into_owned()];
        node_arguments.extend(step.node.iter().map(ToString::to_string));
        let node_output = run_minimal(&interpreter, &node_arguments, node_workspace.path())?;
        assert!(
            node_output.status.success(),
            "published CLI failed at {}: {}",
            step.label,
            String::from_utf8_lossy(&node_output.stderr)
        );

        let mut rust_arguments: Vec<String> =
            vec![format!("--workspace={}", rust_workspace.path().display())];
        rust_arguments.extend(step.native.iter().map(ToString::to_string));
        rust_arguments.push(format!("--timestamp={CLOCK}"));
        let mut command = Command::new(env!("CARGO_BIN_EXE_pm-rust"));
        mutation_differential::isolate_environment(&mut command);
        let rust_output = command
            .args(&rust_arguments)
            .current_dir(rust_workspace.path())
            .output()?;
        assert!(
            rust_output.status.success(),
            "native binary failed at {}: {} {}",
            step.label,
            String::from_utf8_lossy(&rust_output.stdout),
            String::from_utf8_lossy(&rust_output.stderr)
        );

        for artifact in [
            ".agents/pm/tasks/sample-diff.toon",
            ".agents/pm/history/sample-diff.jsonl",
        ] {
            let node_bytes = fs::read(node_workspace.path().join(artifact)).map_err(|error| {
                format!(
                    "published side missing {artifact} after {}: {error}",
                    step.label
                )
            })?;
            let rust_bytes = fs::read(rust_workspace.path().join(artifact)).map_err(|error| {
                format!(
                    "native side missing {artifact} after {}: {error}",
                    step.label
                )
            })?;
            assert_eq!(
                rust_bytes, node_bytes,
                "{} diverges in {artifact}: native vs published",
                step.label
            );
        }
    }
    Ok(())
}
