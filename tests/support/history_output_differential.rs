//! Seeded item history output parity on a synthetic, non-Git tracker.
use super::{
    TestResult, fixture, item, json_lines, native, oracle, orientation_driver, published_cli,
};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Output;

/// Frozen generator seed. The explicit boundary cases supplement the sampled combinations.
const SEED: u64 = 0x7d90_2026_1220_aae1;

/// Uses a wrapping LCG so the case order is stable across platforms.
#[allow(clippy::cast_possible_truncation)]
fn sample(seed: &mut u64, choices: usize) -> usize {
    *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
    ((*seed >> 32) % choices as u64) as usize
}

/// Keeps complete read receipts while allowing all seeded cases to run on a failure.
fn differences(expected: &Output, actual: &Output, args: &[&str]) -> Option<String> {
    (actual.status.code() != expected.status.code()
        || actual.stdout != expected.stdout
        || actual.stderr != expected.stderr)
        .then(|| {
            format!(
                "{args:?}\noracle {:?} {} {}\nnative {:?} {} {}",
                expected.status.code(),
                String::from_utf8_lossy(&expected.stdout),
                String::from_utf8_lossy(&expected.stderr),
                actual.status.code(),
                String::from_utf8_lossy(&actual.stdout),
                String::from_utf8_lossy(&actual.stderr),
            )
        })
}

/// Creates real genesis/update entries plus retained, compacted and damaged variants.
#[allow(clippy::too_many_lines)]
fn history_shapes(driver: &Path, root: &Path) -> TestResult {
    for args in [
        &["init", "sample-", "--defaults"][..],
        &[
            "create",
            "--id",
            "sample-live",
            "--title",
            "Café 🚀",
            "--create-mode",
            "progressive",
            "--author",
            "fixture",
        ][..],
        &[
            "update",
            "sample-live",
            "--title",
            "Révisé",
            "--body",
            "A body",
            "--author",
            "fixture",
        ][..],
        &[
            "update",
            "sample-live",
            "--title",
            "東京",
            "--body",
            "A new body",
            "--author",
            "fixture",
        ][..],
        &[
            "create",
            "--id",
            "sample-redacted",
            "--title",
            "Redaction café",
            "--body",
            "synthetic-redaction-token",
            "--create-mode",
            "progressive",
            "--author",
            "fixture",
        ][..],
        &[
            "history",
            "redact",
            "sample-redacted",
            "--literal",
            "synthetic-redaction-token",
            "--replacement",
            "[redacted]",
            "--message",
            "Fixture redaction",
            "--author",
            "fixture",
        ][..],
    ] {
        let output = oracle(driver, root, args)?;
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    fixture(
        root,
        &[
            item("sample-empty", "Task", "open", 1),
            item("sample-missing", "Task", "open", 1),
        ],
    )?;
    let pm = root.join(".agents/pm");
    let streams = pm.join("history");
    let redacted = fs::read_to_string(streams.join("sample-redacted.jsonl"))?;
    assert!(redacted.contains("[redacted]"));
    assert!(!redacted.contains("synthetic-redaction-token"));
    fs::remove_file(streams.join("sample-missing.jsonl"))?;
    let content = fs::read_to_string(streams.join("sample-live.jsonl"))?;
    let live: Vec<Value> = content
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    assert_eq!(live.len(), 3);
    let mut broken = live.clone();
    broken[1]["record_hash"] = json!("broken");
    fs::write(streams.join("sample-broken.jsonl"), json_lines(&broken))?;
    let mut broken = live.clone();
    let row = broken[1].as_object_mut().ok_or("broken chain row")?;
    row.shift_remove("record_hash");
    row.shift_remove("record_hash_version");
    row.insert("after_hash".to_owned(), json!("broken-chain"));
    fs::write(
        streams.join("sample-broken-chain.jsonl"),
        json_lines(&broken),
    )?;
    fs::write(streams.join("sample-deleted.jsonl"), content)?;
    let mut retained = live;
    for (row, (author, harness, instance, role, topic)) in retained.iter_mut().zip([
        (
            "ana",
            json!("pi"),
            "session-1",
            json!({"value":"dev"}),
            json!(null),
        ),
        (
            "Élodie",
            json!(null),
            "session-2",
            json!({"value":"révision=β"}),
            json!({"value":"日本語"}),
        ),
        (
            "béa",
            json!("codex"),
            "session-1",
            json!(null),
            json!({"value":"日本語"}),
        ),
    ]) {
        row["author"] = json!(author);
        row["agent_harness"] = harness;
        row["agent_instance"] = json!(instance);
        row["agent_provenance"] = json!({"role":role,"topic":topic,"extension-key":{"value":"x"}});
        row["message"] = json!("Texte filtré 🌱");
    }
    retained[0]["op"] = json!("history_compact_baseline");
    retained[0]["context"] = json!({"history_compaction":{"version_offset":40}});
    retained[1]["op"] = json!("rename");
    retained[1]["patch"]
        .as_array_mut()
        .ok_or("rename patch")?
        .push(json!({
            "op":"replace","path":"/metadata/id","value":"sample-renamed"
        }));
    retained[2]["op"] = json!("history_redact");
    retained[2]["patch"]
        .as_array_mut()
        .ok_or("redact patch")?
        .push(json!({
            "op":"remove","path":"/metadata/title"
        }));
    fs::write(streams.join("sample-retained.jsonl"), json_lines(&retained))?;
    retained[0]["context"]["history_compaction"]["version_offset"] = json!("unknown");
    fs::write(streams.join("sample-unmapped.jsonl"), json_lines(&retained))?;
    let settings = pm.join("settings.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&settings)?)?;
    config["history"]["missing_stream"] = json!("strict_error");
    config["agent_identity"]["identity_vocabulary"] =
        json!({"version":3,"aliases":{"Élodie":"pi"}});
    config["agent_identity"]["harness_signals"] = json!([{
        "harness":"fixture-harness","provenance_unavailable_dimensions":["extension-key"]
    }]);
    fs::write(settings, serde_json::to_vec(&config)?)?;
    Ok(())
}

/// Boundary cases interleave validation, encoding and all replay/output projections.
const BOUNDARIES: &[(&str, &[&str])] = &[
    (
        "sample-retained",
        &["--provenance", "--provenance-summary", "--diff", "--json"],
    ),
    (
        "sample-retained",
        &["--provenance", "--provenance-summary", "--diff"],
    ),
    (
        "sample-retained",
        &["--limit=2", "--order=oldest_first", "--diff", "--json"],
    ),
    (
        "sample-retained",
        &[
            "--harness= pi ,",
            "--harness",
            " codex ",
            "--agent-instance=session-1",
            "--provenance-filter= ROLE=dev,topic=日本語",
            "--diff",
            "--json",
        ],
    ),
    (
        "sample-retained",
        &[
            "--provenance-filter",
            "role=dev",
            "--provenance-filter",
            "role=révision=β",
            "--field=title",
            "--limit=1",
            "--format",
            " JSON ",
        ],
    ),
    (
        "sample-retained",
        &[
            "--provenance-filter=extension-key=x",
            "--order",
            "newest_first",
            "--order",
            "oldest_first",
        ],
    ),
    (
        "sample-retained",
        &["--field", "title", "--field", " title ", "--format= TOON "],
    ),
    (
        "sample-retained",
        &["--field=", "--harness=", "--agent-instance=", "--json"],
    ),
    (
        "sample-retained",
        &["--provenance-filter", "unknown=x", "--json"],
    ),
    (
        "sample-retained",
        &["--provenance-filter", "role", "--json"],
    ),
    (
        "sample-retained",
        &["--provenance-filter", " role= ", "--json"],
    ),
    ("sample-retained", &["--provenance-filter=", "--json"]),
    ("sample-retained", &["--limit=bad", "--limit=0x2", "--json"]),
    ("sample-retained", &["--limit", " 1.9 ", "--json"]),
    ("sample-retained", &["--limit=0x1000000000000081", "--json"]),
    (
        "sample-retained",
        &["--limit=0x8000000000000400000000000000000001", "--json"],
    ),
    ("sample-retained", &["--limit=0x", "--json"]),
    ("sample-retained", &["--limit=0x0000", "--json"]),
    ("sample-retained", &["--limit=0xあ", "--json"]),
    ("sample-retained", &["--limit", "1e100", "--json"]),
    ("sample-retained", &["--limit", "Infinity", "--json"]),
    ("sample-retained", &["--limit=-1", "--json"]),
    ("sample-retained", &["--limit", "  ", "--json"]),
    ("sample-retained", &["--order", " newest_first ", "--json"]),
    ("sample-retained", &["--format=invalid", "--format=json"]),
    ("sample-retained", &["--format=invalid", "--json"]),
    ("sample-retained", &["--format=toon", "--json"]),
    ("sample-retained", &["--output-format=json", "--field=body"]),
    ("sample-retained", &["--full", "--provenance", "--json"]),
    ("sample-retained", &["--compact", "--provenance"]),
    (
        "sample-unmapped",
        &["--provenance", "--diff", "--order=oldest_first"],
    ),
    ("sample-unmapped", &["--limit=1", "--json"]),
    (
        "sample-live",
        &[
            "--verify",
            "--fail-on-warn",
            "--limit=0",
            "--diff",
            "--json",
        ],
    ),
    (
        "sample-broken",
        &["--harness=no-match", "--verify", "--strict-exit", "--json"],
    ),
    (
        "sample-broken-chain",
        &["--diff", "--verify", "--fail-on-warn"],
    ),
    (
        "sample-redacted",
        &["--full", "--verify", "--strict-exit", "--diff", "--json"],
    ),
    ("sample-broken", &["--strict-exit", "--json"]),
    (
        "sample-empty",
        &["--verify", "--diff", "--provenance-summary", "--json"],
    ),
    ("sample-missing", &["--verify", "--strict-exit", "--json"]),
    ("sample-unknown", &["--format=invalid", "--json"]),
    (
        " #SAMPLE-DELETED ",
        &["--verify", "--diff", "--full", "--json"],
    ),
];

/// Samples independent option axes without weak assertions or oracle-specific normalization.
fn seeded_cases() -> Vec<Vec<&'static str>> {
    let shapes = [
        "sample-live",
        "sample-retained",
        "sample-unmapped",
        "sample-deleted",
        "sample-empty",
        "sample-broken",
    ];
    let axes: &[&[&[&str]]] = &[
        &[&[], &["--compact"], &["--full"], &["--provenance"]],
        &[&[], &["--json"], &["--format=toon"], &["--format=json"]],
        &[&[], &["--order=oldest_first"], &["--order", "newest_first"]],
        &[&[], &["--limit=0"], &["--limit=2"], &["--limit", " 1e1 "]],
        &[
            &[],
            &["--harness", "pi"],
            &["--agent-instance", "session-1"],
            &["--provenance-filter", " topic = 日本語 "],
        ],
        &[&[], &["--provenance-summary"]],
        &[&[], &["--diff"], &["--field=body"], &["--field=title"]],
        &[&[], &["--verify"], &["--verify", "--strict-exit"]],
    ];
    let mut seed = SEED;
    (0..64)
        .map(|_| {
            let mut args = vec!["history", shapes[sample(&mut seed, shapes.len())]];
            for choices in axes {
                args.extend_from_slice(choices[sample(&mut seed, choices.len())]);
            }
            args
        })
        .collect()
}

/// Runs every fixed and seeded case with exact process comparisons.
#[test]
fn seeded_history_output_matches_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("seeded history output") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    history_shapes(&driver, root.path())?;
    let before = super::calendar_authoritative_bytes(&root.path().join(".agents/pm"))?;
    let fixed = BOUNDARIES.iter().map(|(id, opts)| {
        let mut args = vec!["history", id];
        args.extend_from_slice(opts);
        args
    });
    let mut errors = Vec::new();
    for (index, args) in fixed.chain(seeded_cases()).enumerate() {
        let expected = oracle(&driver, root.path(), &args)?;
        if index >= BOUNDARIES.len() {
            assert!(
                !expected.stdout.is_empty() && expected.stderr.is_empty(),
                "invalid seeded case {args:?}: {}",
                String::from_utf8_lossy(&expected.stderr)
            );
        }
        let actual = native(root.path(), &args)?;
        errors.extend(differences(&expected, &actual, &args));
    }
    assert_eq!(
        super::calendar_authoritative_bytes(&root.path().join(".agents/pm"))?,
        before
    );
    assert!(
        errors.is_empty(),
        "{} cases diverged (seed {SEED:#x})\n{}",
        errors.len(),
        errors
            .iter()
            .take(12)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
    Ok(())
}

/// Covers output encoding precedence, pointer replay and intentionally refused shapes.
#[test]
#[allow(clippy::too_many_lines)]
fn history_output_boundaries_match_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("history output boundaries") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let driver = orientation_driver(scratch.path(), &published)?;
    let root = tempfile::tempdir()?;
    let pm = root.path().join(".agents/pm");
    assert!(
        oracle(&driver, root.path(), &["init", "sample-", "--defaults"])?
            .status
            .success()
    );
    fixture(root.path(), &[item("sample-missing", "Task", "open", 1)])?;
    let settings = pm.join("settings.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&settings)?)?;
    config["history"]["missing_stream"] = json!("auto_create");
    config["output"]["default_format"] = json!("json");
    config["agent_identity"]["harness_signals"] = json!([{
        "harness":"fixture-harness",
        "provenance_environment_keys":{"custom-key":["FIXTURE_ONLY"]},
        "provenance_unavailable_dimensions":["not--declared"]
    }]);
    fs::write(&settings, serde_json::to_vec(&config)?)?;
    let stream = pm.join("history/sample-missing.jsonl");
    fs::remove_file(&stream)?;
    let args = ["history", "sample-missing", "--verify"];
    let actual = native(root.path(), &args)?;
    assert!(!stream.exists());
    super::compare(&oracle(&driver, root.path(), &args)?, &actual, &args);
    assert!(stream.exists());

    let mut rows = vec![
        json!({"op":"create","author":"café","patch":[{"op":"replace","path":"","value":{"metadata":{"title":"retained","a/b":1},"body":""}}]}),
        json!({"op":"update","author":"zoë","agent_harness":"  fixture ","agent_provenance":{"custom-key":{"value":"é"}},"patch":[{"op":"copy","from":"","path":"/metadata/snapshot"},{"op":"replace","path":"/metadata/a~1b","value":2}]}),
        json!({"op":"update","author":"zoë","patch":[{"op":"remove","path":"/metadata/absent"}]}),
    ];
    let pointers = pm.join("history/sample-pointers.jsonl");
    fs::write(&pointers, json_lines(&rows))?;
    let mut errors = Vec::new();
    for args in [
        &["history", "sample-pointers"][..],
        &[
            "--json",
            "history",
            "sample-pointers",
            "--diff",
            "--order=oldest_first",
        ][..],
        &[
            "--output-format=toon",
            "history",
            "sample-pointers",
            "--field=root",
        ][..],
        &[
            "history",
            "sample-pointers",
            "--provenance-summary",
            "--provenance-filter=custom-key=é",
        ][..],
        &["history", "sample-pointers", "--output-format=BOGUS"][..],
        &["history", "sample-pointers", "--format", "BOGUS"][..],
        &[
            "history",
            "sample-pointers",
            "--provenance-filter",
            "=value",
        ][..],
        &["history", "sample-pointers", "--limit=0b10", "--full"][..],
        &["history", "sample-pointers", "--limit=2", "--field=a/b"][..],
    ] {
        let expected = oracle(&driver, root.path(), args)?;
        let actual = native(root.path(), args)?;
        errors.extend(differences(&expected, &actual, args));
    }
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    for (args, code) in [
        (
            &[
                "history",
                "sample-pointers",
                "--id=sample-pointers",
                "--json",
            ][..],
            "unsupported_native_option",
        ),
        (
            &["history", "_workspace", "--json"][..],
            "unsupported_native_value",
        ),
        (
            &[
                "history",
                "sample-pointers",
                "--output-session",
                "state",
                "--json",
            ][..],
            "unsupported_native_option",
        ),
        (
            &[
                "--output-budget",
                "100",
                "history",
                "sample-pointers",
                "--json",
            ][..],
            "unsupported_native_option",
        ),
    ] {
        assert_typed_refusal(root.path(), args, code)?;
    }
    rows[0]["bridge"] = json!(true);
    fs::write(&pointers, json_lines(&rows))?;
    assert_typed_refusal(
        root.path(),
        &["history", "sample-pointers", "--verify", "--json"],
        "unsupported_native_value",
    )?;
    for malformed in [
        json!({"op":"add","path":"/body","from":0}),
        json!({"op":"add","path":0}),
    ] {
        rows[0]["patch"] = json!([malformed]);
        fs::write(&pointers, json_lines(&rows))?;
        assert_typed_refusal(
            root.path(),
            &["history", "sample-pointers", "--diff", "--json"],
            "unsupported_native_value",
        )?;
    }
    Ok(())
}

/// Requires a structured refusal without a partial history packet.
fn assert_typed_refusal(root: &Path, args: &[&str], code: &str) -> TestResult {
    let output = native(root, args)?;
    assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
    assert!(output.stdout.is_empty());
    let payload: Value = serde_json::from_slice(&output.stderr)?;
    assert_eq!(payload["code"], code, "{args:?}: {payload}");
    Ok(())
}

/// Exercises library callers and the retained stream's numeric and legacy boundaries.
#[test]
fn history_output_library_retained_boundaries() -> TestResult {
    let root = tempfile::tempdir()?;
    fixture(root.path(), &[])?;
    let pm = root.path().join(".agents/pm");
    let settings = pm.join("settings.json");
    fs::write(&settings, "{}")?;
    let workspace = pm_rust::Workspace::discover(root.path())?;
    for options in [
        pm_rust::HistoryOptions {
            order: Some("bad".to_owned()),
            ..Default::default()
        },
        pm_rust::HistoryOptions {
            limit: Some("bad".to_owned()),
            ..Default::default()
        },
    ] {
        assert!(workspace.history("legacy", &options).is_err());
    }
    let stream = pm.join("history/legacy.jsonl");
    let mut baseline = json!({
        "op":"history_compact_baseline",
        "patch":[
            {"op":null,"path":"/metadata/ignored"},
            {"op":"copy","path":"/metadata/title","from":""},
            {"op":"add","path":null}
        ],
        "context":{"history_compaction":{"version_offset":40}}
    });
    let options = pm_rust::HistoryOptions {
        provenance_summary: true,
        ..Default::default()
    };
    fs::write(&stream, json_lines(std::slice::from_ref(&baseline)))?;
    let packet = workspace.history("legacy", &options)?;
    assert_eq!(
        packet["compact_history"][0]["changed_fields"],
        json!(["title"])
    );
    assert_eq!(
        packet["provenance_summary"]["harness"]["unresolved_authors"],
        json!([{"entries":1}])
    );
    assert_eq!(packet["version_addressing"]["offset"], 40);
    for unavailable in [
        json!(-1),
        json!(1.5),
        json!(9_007_199_254_740_991u64),
        json!(9_007_199_254_740_992u64),
    ] {
        baseline["context"]["history_compaction"]["version_offset"] = unavailable;
        fs::write(&stream, json_lines(std::slice::from_ref(&baseline)))?;
        assert_eq!(
            workspace.history("legacy", &options)?["version_addressing"]["offset"],
            Value::Null
        );
    }

    let config = json!({"id_prefix":"---","agent_identity":{"harness_signals":[{
        "harness":"fixture-harness",
        "provenance_resolvers":{"key2":"ai_agent_version"},
        "provenance_unavailable_dimensions":["invalid!"]
    }]}});
    fs::write(settings, serde_json::to_vec(&config)?)?;
    fs::write(
        pm.join("history/pm-legacy.jsonl"),
        json_lines(&[
            json!({"op":"update","author":"zoë","agent_harness":"  ","agent_provenance":null}),
            json!({"op":"update","author":"ana"}),
        ]),
    )?;
    let packet = workspace.history("legacy", &options)?;
    assert_eq!(packet["compact_history"][0]["patch_ops"], 0);
    assert_eq!(
        packet["provenance_summary"]["dimensions"][1]["dimension"],
        "key2"
    );
    assert_eq!(
        packet["provenance_summary"]["harness"]["unresolved_authors"],
        json!([{"author":"ana","entries":1},{"author":"zoë","entries":1}])
    );
    let provenance = pm_rust::HistoryOptions {
        provenance: true,
        ..Default::default()
    };
    let packet = workspace.history("legacy", &provenance)?;
    assert_eq!(
        packet["provenance_history"][0]["agent_provenance"],
        json!({})
    );
    assert_eq!(
        packet["provenance_history"][1]["agent_provenance"],
        json!({})
    );
    let diffs = pm_rust::HistoryOptions {
        diff: true,
        ..Default::default()
    };
    assert!(matches!(workspace.history("legacy", &diffs),
        Err(pm_rust::PmRustError::CommandRefusal { context, .. }) if context["code"] == "unsupported_native_value"));
    Ok(())
}

/// Shared parser, cursor discovery and delivery errors stay scoped to the requested command.
#[test]
#[allow(clippy::too_many_lines)]
fn history_output_shared_boundaries() -> TestResult {
    use std::process::Stdio;

    let root = tempfile::tempdir()?;
    let pm = root.path().join(".agents/pm");
    fixture(root.path(), &[item("sample-one", "Task", "open", 1)])?;
    fs::write(
        pm.join("settings.json"),
        r#"{"id_prefix":"sample-","item_format":"toon"}"#,
    )?;
    let scope = pm.to_str().ok_or("tracker path UTF-8")?;
    let absent = pm.join("missing");
    let absent = absent.to_str().ok_or("missing path UTF-8")?;
    let workspace = pm_rust::Workspace::discover(root.path())?;
    let list = workspace.list_page(
        &pm_rust::ItemFilter::default(),
        &pm_rust::ListOptions {
            full: true,
            output_budget: Some("6000".to_owned()),
            ..Default::default()
        },
        super::CLOCK,
    )?;
    assert_eq!(list["read_output"]["command"], "list");

    let args = ["item", "deps", "sample-one", "--format", "graph", "--json"];
    assert!(native(root.path(), &args)?.status.success());
    for args in [
        &["--note"][..],
        &["--pm-path", scope, "capabilities", "--note"][..],
        &[
            "--pm-path",
            scope,
            "--expect-hash",
            "invalid",
            "update",
            "sample-one",
            "--title",
            "Changed",
        ][..],
        &[
            "--expect-hash",
            "--pm-path",
            scope,
            "update",
            "sample-one",
            "--title",
            "Changed",
        ][..],
        &["--pm-path", absent, "list", "--json"][..],
        &["--pm-path", absent, "context", "--json"][..],
        &["context", "--section", "unknown", "--json"][..],
    ] {
        let output = native(root.path(), args)?;
        assert!(!output.status.success(), "{args:?}");
    }
    for (limit, code) in [
        ("NaN", "invalid_argument_value"),
        ("-1", "invalid_argument_value"),
        ("1.5", "invalid_argument_value"),
        ("1e100", "unsupported_native_value"),
    ] {
        assert_typed_refusal(root.path(), &["context", "--limit", limit, "--json"], code)?;
    }

    let path = pm.join("history/sample-one.jsonl");
    let bytes = json_lines(&[json!({"op":"comment","message":"x".repeat(200_000),"patch":[]})]);
    fs::write(&path, &bytes)?;
    let mut child =
        super::native_invocation(root.path(), &["history", "sample-one", "--full", "--json"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
    drop(child.stdout.take());
    assert!(!child.wait_with_output()?.status.success());
    assert_eq!(fs::read_to_string(path)?, bytes);
    fs::write(pm.join("settings.json"), "{")?;
    assert!(
        !native(root.path(), &["history", "sample-one", "--json"])?
            .status
            .success()
    );
    Ok(())
}

/// Holds both history collections across wire ceilings and the full-projection override.
#[test]
fn history_output_bounded_diff_matrix_matches_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("bounded history diffs") else {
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
    let history = root.path().join(".agents/pm/history");
    let mut failures = Vec::new();
    for (name, count, width) in [
        ("sample-many", 180, 7),
        ("sample-long", 3, 3800),
        ("sample-mixed", 36, 410),
    ] {
        let rows: Vec<_> = (0..count).map(|index| json!({
            "ts": super::CLOCK, "op":"update", "author":"fixture",
            "message": format!("{index} {}", "note ".repeat(70)),
            "patch":[
                {"op":"replace","path":"/body","value":format!("{index}\n{}", "é界".repeat(width))},
                {"op":"add","path":"/metadata/tags","value":["one","two","three"]}
            ]
        })).collect();
        fs::write(history.join(format!("{name}.jsonl")), json_lines(&rows))?;
        let mut projections = vec![
            &["--diff"][..],
            &["--compact", "--diff", "--order=oldest_first"],
            &["--provenance", "--field=body"],
            &["--full", "--field=tags"],
            &["--provenance", "--diff", "--limit=3"],
        ];
        if name == "sample-long" {
            projections.extend([
                &["--diff", "--limit=9007199254740992"][..],
                &["--diff", "--limit=\u{feff}2"],
                &["--diff", "--limit=+3"],
            ]);
        }
        for format in ["--format=json", "--format=toon"] {
            for options in &projections {
                let mut args = vec!["history", name, format];
                args.extend_from_slice(options);
                let expected = oracle(&driver, root.path(), &args)?;
                let actual = native(root.path(), &args)?;
                if actual.status.code() != expected.status.code()
                    || actual.stdout != expected.stdout
                    || actual.stderr != expected.stderr
                {
                    failures.push(format!(
                        "{args:?}: status {:?}/{:?}, stdout lengths {}/{}, stderr equal {}",
                        actual.status.code(),
                        expected.status.code(),
                        actual.stdout.len(),
                        expected.stdout.len(),
                        actual.stderr == expected.stderr
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

/// Leading host switches, repeated controls, prefix changes and unusual field names.
#[test]
#[allow(clippy::too_many_lines)]
fn history_output_review_boundaries_match_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("history review boundaries") else {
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
    let tracker = root.path().join(".agents/pm");
    fs::create_dir_all(tracker.join("history"))?;
    let path = tracker.join("settings.json");
    let mut settings: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let mut failures = Vec::new();
    let mut check = |args: &[&str]| -> TestResult {
        let expected = oracle(&driver, root.path(), args)?;
        failures.extend(differences(&expected, &native(root.path(), args)?, args));
        Ok(())
    };
    for host in [&["--json"][..], &["--output-format=toon"], &[]] {
        for flags in [
            &["--strict-exit"][..],
            &["--limit=2", "--limit=bad"],
            &["--order=oldest_first", "--order=bad"],
        ] {
            check(&[host, &["history", "sample-a"], flags].concat())?;
        }
        check(&[host, &["history", " "]].concat())?;
    }
    for (id, change) in [
        (
            "sample-fields",
            json!([
                {"op":"add","path":"/metadata/root","value":"r"},
                {"op":"add","path":"/metadata/metadata","value":"m"},
                {"op":"add","path":"/metadata/body","value":"b"},
                {"op":"add","path":"/metadata/constructor","value":1}
            ]),
        ),
        (
            "sample-number",
            json!([{"op":"replace","path":"","value":5}]),
        ),
        (
            "sample-metadata",
            json!([{"op":"replace","path":"/metadata","value":5}]),
        ),
        (
            "sample-array",
            json!([{"op":"replace","path":"/metadata","value":["a"]}]),
        ),
        (
            "sample-prototype",
            json!([{"op":"add","path":"/metadata/__proto__","value":{}}]),
        ),
    ] {
        let rows: Vec<_> = [
            json!([{"op":"add","path":"/metadata/title","value":"t"}]),
            change,
        ]
        .into_iter()
        .map(|patch| {
            json!({"ts":"2026-01-01T00:00:00.000Z","author":"a","op":"update","patch":patch,"before_hash":"x","after_hash":"y"})
        })
        .collect();
        fs::write(
            tracker.join("history").join(format!("{id}.jsonl")),
            json_lines(&rows),
        )?;
        if matches!(id, "sample-array" | "sample-prototype") {
            assert_typed_refusal(
                root.path(),
                &["history", id, "--diff", "--json"],
                "unsupported_native_value",
            )?;
        } else {
            check(&["history", id, "--diff", "--json"])?;
        }
    }
    // Only the state that leads to a selected record matters.
    let row = |author: &str, patch: Value| json!({"ts":"2026-01-01T00:00:00.000Z","author":author,"op":"update","patch":patch,"before_hash":"x","after_hash":"y","author_metadata":{"harness":author}});
    let title = json!([{"op":"add","path":"/metadata/title","value":"t"}]);
    for (id, change) in [
        (
            "sample-later-array",
            json!([{"op":"replace","path":"/metadata","value":["a"]}]),
        ),
        (
            "sample-partial-array",
            json!([{"op":"replace","path":"/metadata","value":[]},{"op":"test","path":"/body","value":"other"}]),
        ),
        (
            "sample-moved-body",
            json!([{"op":"move","from":"/body","path":"/metadata/old"},{"op":"add","path":"/body","value":"n"}]),
        ),
    ] {
        fs::write(
            tracker.join("history").join(format!("{id}.jsonl")),
            json_lines(&[row("a", title.clone()), row("b", change)]),
        )?;
        check(&["history", id, "--diff", "--json", "--harness=a"])?;
        if id != "sample-later-array" {
            check(&["history", id, "--diff", "--json"])?;
        }
    }
    for prefix in ["new-", "", "Ab_C-"] {
        settings["id_prefix"] = json!(prefix);
        fs::write(&path, settings.to_string())?;
        for id in ["sample-a", "a", "sample-fields", ".", ".."] {
            check(&["history", id])?;
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

/// Compares history validation and dependency receipts in both wire encodings.
#[test]
fn history_output_error_encoding_matches_oracle() -> TestResult {
    let Some(published) = published_cli::published_cli_or_skip("history error encoding") else {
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
    let mut failures = Vec::new();
    for config in ["toon", "json"] {
        let path = root.path().join(".agents/pm/settings.json");
        let mut settings: Value = serde_json::from_slice(&fs::read(&path)?)?;
        settings["output"]["default_format"] = json!(config);
        fs::write(path, serde_json::to_vec(&settings)?)?;
        for flags in [
            &["--limit=bad"][..],
            &["--order=bad"],
            &["--compact", "--full"],
            &["--provenance", "--full"],
            &["--provenance-filter", "unknown=x"],
            &["--provenance-filter", "role="],
            &["--strict-exit"],
            &["--fail-on-warn"],
            &["--strict-exit", "--fail-on-warn"],
            &[
                "--harness=unknown",
                "--agent-instance=unknown",
                "--diff",
                "--field=",
                "--provenance-summary",
                "--verify",
                "--limit=bad",
            ],
        ] {
            for format in [&[][..], &["--format=toon"], &["--format=json"]] {
                let mut args = vec!["history", "sample-a"];
                args.extend_from_slice(flags);
                args.extend_from_slice(format);
                let expected = oracle(&driver, root.path(), &args)?;
                assert_eq!(expected.status.code(), Some(2), "{args:?}");
                failures.extend(differences(&expected, &native(root.path(), &args)?, &args));
            }
        }
    }
    for flags in [
        &["--format", " JSON ", "--order=bad"][..],
        &["--format=json", "--format=", "--order=bad"],
        &["--format=json", "--format=invalid", "--order=bad"],
        &["--format=json", "--output-format=toon", "--order=bad"],
        &["--format=toon", "--output-format=json", "--order=bad"],
        &["--json", "--format=invalid"],
        &["--format=invalid"],
    ] {
        let mut args = vec!["history", "sample-a"];
        args.extend_from_slice(flags);
        failures.extend(differences(
            &oracle(&driver, root.path(), &args)?,
            &native(root.path(), &args)?,
            &args,
        ));
    }
    assert!(
        failures.is_empty(),
        "{} cases diverged\n{}",
        failures.len(),
        failures
            .iter()
            .take(6)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
    Ok(())
}
