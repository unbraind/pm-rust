//! Focus ranking, packing, lifecycle and agenda boundary acceptance.
use super::*;
use std::{fmt::Write as _, fs};
thread_local! {
    /// Counts stream opens by the real context reader on this test thread.
    pub(crate) static HISTORY_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
const NOW: &str = "2026-08-22T10:00:00.000Z";

/// Validation belongs to the stored document; external ignored aliases retain lifecycle semantics.
#[test]
fn review154_external_schema_and_partial_context() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    let mut settings: Value = serde_json::from_str(include_str!("../fixtures/list-settings.json"))?;
    settings["id_prefix"] = json!("sample-");
    settings["context"]["activity_limit"] = json!(2.0);
    fs::write(
        workspace.pm_root().join("settings.json"),
        settings.to_string(),
    )?;
    fs::create_dir_all(workspace.pm_root().join("schema"))?;
    fs::write(
        workspace.pm_root().join("schema/statuses.json"),
        r#"{"statuses":[{"id":"done","label":"Done","roles":["terminal"],"aliases":[null]}]}"#,
    )?;
    fs::write(
        workspace.pm_root().join("tasks/sample-done.toon"),
        toon_format::encode_default(&item("sample-done", "done"))?,
    )?;
    fs::write(
        workspace.pm_root().join("tasks/sample-open.toon"),
        toon_format::encode_default(&item("sample-open", "open"))?,
    )?;
    let options = ContextOptions {
        intent: Some("orient".into()),
        token_budget: Some("10000".into()),
        no_extension_health: true,
        ..Default::default()
    };
    assert!(
        workspace.context_settings_warning().is_none(),
        "review154: valid stored settings must survive external null aliases"
    );
    let result = workspace.context_with_global(&options, NOW, None)?;
    assert!(
        result.settings_warning().is_none(),
        "review154: merged schema must not invalidate stored settings"
    );
    assert_eq!(
        result["summary"]["active_items"], 1,
        "review154: terminal schema must remain active"
    );
    fs::write(
        workspace.pm_root().join("tasks/sample-broken.toon"),
        "<<<<<<< branch\nid: sample-broken\n=======\nid: other\n>>>>>>> main\n",
    )?;
    let partial = workspace.context_with_global(&options, NOW, None);
    assert!(
        partial.is_ok(),
        "review154: unreadable item must preserve a partial packet"
    );
    let result = partial?;
    assert_eq!(
        result["summary"]["total_items"], 2,
        "review154: unreadable item must not abort remaining context"
    );
    assert!(
        result["warnings"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|warning| warning == "item_list_item_read_failed:tasks/sample-broken.toon"),
        "review154: partial context must disclose the unreadable item"
    );
    for value in [" ", "\t", "\u{feff}"] {
        assert!(
            matches!(
                workspace.context_with_global(
                    &ContextOptions {
                        activity_limit: Some(value.into()),
                        ..Default::default()
                    },
                    NOW,
                    None
                ),
                Err(PmRustError::CommandRefusal { .. })
            ),
            "review154: whitespace-only activity limits must refuse"
        );
    }
    assert!(
        workspace
            .context_with_global(
                &ContextOptions {
                    activity_limit: Some(String::new()),
                    ..Default::default()
                },
                NOW,
                None
            )
            .is_ok(),
        "review154: empty activity limit keeps default behavior"
    );
    review154_item_io_and_duplicates(&workspace, &options)?;
    Ok(())
}
/// Item read failures preserve partial packets, while ambiguous identities remain fatal.
fn review154_item_io_and_duplicates(
    workspace: &Workspace,
    options: &ContextOptions,
) -> Result<(), Box<dyn std::error::Error>> {
    fs::write(
        workspace.pm_root().join("tasks/sample-unreadable.toon"),
        [0xff],
    )?;
    for toon in [false, true] {
        let unreadable = workspace.context_with_global(
            &ContextOptions {
                toon,
                ..options.clone()
            },
            NOW,
            None,
        )?;
        assert!(
        unreadable["warnings"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|warning| warning == "item_list_item_read_failed:tasks/sample-unreadable.toon"),
        "review154: item I/O failures preserve partial context with an explicit warning"
    );
        assert_eq!(unreadable["summary"]["total_items"], 2);
        assert_eq!(
            unreadable["context_intent"]["estimated_tokens"],
            crate::read_output::measure_intent(&unreadable, toon),
            "review154: partial warning bytes must enter the selected intent estimate"
        );
    }
    fs::create_dir(workspace.pm_root().join("custom"))?;
    fs::copy(
        workspace.pm_root().join("tasks/sample-open.toon"),
        workspace.pm_root().join("custom/sample-open.toon"),
    )?;
    assert!(
        matches!(
            workspace.context_with_global(options, NOW, None),
            Err(PmRustError::DuplicateItemId { .. })
        ),
        "review154: partial context must retain fatal duplicate-identity refusals"
    );
    Ok(())
}

/// Creates a minimal real tracker and validated lifecycle registry.
fn workspace() -> Result<(tempfile::TempDir, Workspace, Lifecycle), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let pm = root.path().join(".agents/pm");
    fs::create_dir_all(pm.join("tasks"))?;
    fs::create_dir(pm.join("history"))?;
    fs::write(
        pm.join("settings.json"),
        r#"{"id_prefix":"sample-","item_format":"toon","author_default":"fixture"}"#,
    )?;
    let workspace = Workspace::discover(root.path())?;
    let lifecycle = Lifecycle::load(workspace.pm_root())?;
    Ok((root, workspace, lifecycle))
}
/// Loads ranking input through the production stream reader.
fn recency(workspace: &Workspace, row: &Value) -> Result<String, PmRustError> {
    Ok(super::recency(
        &context_records(workspace, text(row, "id"))?,
        row,
    ))
}

/// Exercises ranking with the same history summaries used by context.
fn ranked(
    workspace: &Workspace,
    rows: &[Value],
    now: &str,
    lifecycle: &Lifecycle,
    author: &str,
    affinity: &Affinity,
) -> Result<Vec<(Value, f64)>, PmRustError> {
    let history = super::context_history(
        workspace,
        rows,
        lifecycle,
        &json!({}),
        time::OffsetDateTime::UNIX_EPOCH,
        None,
    )?;
    super::ranked(&history.ranks, rows, now, lifecycle, author, affinity, None)
}

/// Builds metadata with controlled signal and lifecycle inputs.
fn item(id: &str, status: &str) -> Value {
    json!({"id":id,"title":id,"description":"","type":"Task","status":status,"priority":2,"tags":[],"created_at":NOW,"updated_at":NOW})
}

/// SDK intents retain intent estimates and read-output receipts for the selected wire format.
#[test]
fn context_intent_sdk_budget_boundaries() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    let mut row = item("sample-budget", "open");
    row["title"] = json!("Retained budget evidence ".repeat(8));
    row["tags"] = json!((0..300).map(|i| format!("tag-{i:03}")).collect::<Vec<_>>());
    fs::write(
        workspace.pm_root().join("tasks/sample-budget.toon"),
        toon_format::encode_default(&row)?,
    )?;
    let mut saw_wire_receipt = false;
    let mut saw_omitted_intent = false;
    for name in ["orient", "handoff"] {
        for toon in [false, true] {
            let range = 256usize..=2300;
            let count = range.clone().count();
            let step = count.div_ceil(crate::test_depth::depth(count));
            // Quick CI samples the entire interval and always probes decimal boundaries.
            // Deep runs still exercise every integer budget.
            let budgets = range
                .step_by(step)
                .chain([999, 1000, 2299, 2300, 3000, 5000])
                .map(|n| n.to_string());
            for budget in budgets {
                let result = workspace.context_with_global(
                    &ContextOptions {
                        intent: Some(name.to_owned()),
                        token_budget: Some(budget.clone()),
                        limit: Some("1".to_owned()),
                        toon,
                        ..Default::default()
                    },
                    NOW,
                    None,
                )?;
                if result.get("output_budget_exceeded").is_none() {
                    // proof-behavior
                    assert!(
                        result["context_intent"].is_object(),
                        "each intent retains its own receipt: {name}, toon={toon}, budget={budget}"
                    );
                    // proof-behavior
                    assert_eq!(result["context_intent"]["intent"], name);
                    saw_omitted_intent |= result["context_intent"]["result_omitted"] == true;
                    if result["context_intent"]["within_budget"] == true {
                        // proof-behavior
                        assert!(
                            crate::read_output::measure(&result, toon)
                                <= budget.parse::<usize>()?,
                            "intent exceeds {budget}: {name}, toon={toon}"
                        );
                    }
                    if result["context_intent"]["result_omitted"] != true {
                        // proof-behavior
                        assert_eq!(
                            result["context_intent"]["estimated_tokens"],
                            crate::read_output::measure(&result, toon)
                        );
                    }
                }
                if result["read_output"].is_object() {
                    saw_wire_receipt = true;
                    let wire = if toon {
                        crate::stringify_toon(&result)?
                    } else {
                        result.stringify_read_json()
                    };
                    let measured = wire.len().div_ceil(4);
                    // proof-behavior
                    assert_eq!(result["read_output"]["estimated_tokens"], measured);
                    if result["read_output"]["within_budget"] == true {
                        // proof-behavior
                        assert!(
                            measured <= budget.parse::<usize>()?,
                            "wire estimate {measured} exceeds {budget}: {name}, toon={toon}"
                        );
                    }
                }
            }
        }
    }
    // proof-behavior
    assert!(
        saw_wire_receipt,
        "must certify intent omission with a separate wire receipt"
    );
    // proof-behavior
    assert!(
        saw_omitted_intent,
        "must retain the omitted intent estimate"
    );
    assert_sdk_intent_overrides(&workspace)?;
    assert_sdk_intent_refusals(&workspace)?;
    Ok(())
}

/// An SDK continuation that exceeds the handoff budget keeps its omission receipts.
#[test]
fn context_intent_sdk_omitted_continuation() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    for index in 0..4 {
        let id = format!("sample-{index}");
        let row = item(&id, "open");
        fs::write(
            workspace.pm_root().join(format!("tasks/{id}.toon")),
            toon_format::encode_default(&row)?,
        )?;
    }
    let mut history = String::new();
    for index in 0..100 {
        let row = json!({
            "ts": "2026-08-21T10:00:00.000Z",
            "op": "update",
            "author": "fixture",
            "message": format!("Retained evidence row {index}"),
        });
        writeln!(history, "{row}")?;
    }
    fs::write(
        workspace.pm_root().join("history/sample-deleted.jsonl"),
        history,
    )?;
    let options = ContextOptions {
        intent: Some("handoff".to_owned()),
        activity_limit: Some("1".to_owned()),
        no_extension_health: true,
        ..Default::default()
    };
    let first = workspace.context_with_global(&options, NOW, None)?;
    let cursor = first["next_cursor"]
        .as_str()
        .ok_or("missing handoff cursor")?;
    let continuation = workspace.context_with_global(
        &ContextOptions {
            after: Some(cursor.to_owned()),
            activity_limit: Some("100".to_owned()),
            ..options
        },
        NOW,
        None,
    )?;
    assert_eq!(continuation["context_intent"]["result_omitted"], true);
    assert_eq!(continuation["read_output"]["result_omitted"], true);
    assert_eq!(
        continuation["budget_exceeded"]["reason"],
        "declared_budget_infeasible"
    );
    assert!(continuation.get("continuation_contract").is_none());
    Ok(())
}

/// Explicit SDK controls retain their precedence over core intent defaults.
fn assert_sdk_intent_overrides(workspace: &Workspace) -> Result<(), Box<dyn std::error::Error>> {
    let explicit = workspace.context_with_global(
        &ContextOptions {
            intent: Some("orient".to_owned()),
            token_budget: Some("10000".to_owned()),
            sections: vec!["progress".to_owned()],
            depth: Some("brief".to_owned()),
            activity_limit: Some("2".to_owned()),
            ..Default::default()
        },
        NOW,
        None,
    )?;
    assert_eq!(explicit["depth"], "brief");
    assert!(explicit["progress"].is_array());
    assert!(explicit.get("hierarchy").is_none());
    let explicit_depth = workspace.context_with_global(
        &ContextOptions {
            intent: Some("handoff".to_owned()),
            token_budget: Some("10000".to_owned()),
            depth: Some("brief".to_owned()),
            ..Default::default()
        },
        NOW,
        None,
    )?;
    assert_eq!(explicit_depth["depth"], "brief");
    Ok(())
}

/// SDK entry points retain the typed refusal from intent preparation.
fn assert_sdk_intent_refusals(workspace: &Workspace) -> Result<(), Box<dyn std::error::Error>> {
    for (intent, token_budget, code) in [
        ("unknown", None, "unsupported_native_context"),
        ("orient", Some("255"), "invalid_argument_value"),
    ] {
        let error = workspace
            .context_with_global(
                &ContextOptions {
                    intent: Some(intent.to_owned()),
                    token_budget: token_budget.map(str::to_owned),
                    ..Default::default()
                },
                NOW,
                None,
            )
            .err()
            .ok_or("SDK context must preserve intent preparation refusals")?;
        assert!(
            matches!(error, PmRustError::CommandRefusal { context: ref payload, .. } if payload["code"] == code)
        );
    }
    Ok(())
}

/// Partial settings remain readable; unsupported context shapes refuse before projection.
#[test]
fn context_settings_shape_boundaries() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    let row = item("sample-settings", "open");
    let item_path = workspace.pm_root().join("tasks/sample-settings.toon");
    fs::write(&item_path, toon_format::encode_default(&row)?)?;
    let before = fs::read(&item_path)?;
    let activity = workspace.context_with_global(
        &ContextOptions {
            sections: vec!["activity".to_owned()],
            activity_limit: Some("0".to_owned()),
            ..Default::default()
        },
        NOW,
        None,
    )?;
    // proof-behavior
    assert_eq!(activity["activity"], json!([]));
    for raw in ["bad", "-1", "1.5"] {
        let error = workspace
            .context_with_global(
                &ContextOptions {
                    activity_limit: Some(raw.to_owned()),
                    ..Default::default()
                },
                NOW,
                None,
            )
            .err()
            .ok_or("invalid activity limits must refuse before projection")?;
        // proof-behavior
        assert!(
            error
                .to_string()
                .contains("--activity-limit must be a non-negative integer")
        );
        // proof-behavior
        assert_eq!(fs::read(&item_path)?, before);
    }
    fs::write(
        workspace.pm_root().join("settings.json"),
        json!({"id_prefix":"sample-","item_format":"toon","context":{}}).to_string(),
    )?;
    let repeated = workspace.context_with_global(
        &ContextOptions {
            sections: vec!["activity".to_owned(), "activity".to_owned()],
            activity_limit: Some("0".to_owned()),
            ..Default::default()
        },
        NOW,
        None,
    )?;
    // proof-behavior
    assert_eq!(repeated["activity"], activity["activity"]);
    // proof-behavior
    assert!(
        workspace
            .context_with_global(
                &ContextOptions {
                    sections: vec!["unknown".to_owned()],
                    ..Default::default()
                },
                NOW,
                None,
            )
            .is_err()
    );
    for context in [
        Value::Null,
        json!("legacy"),
        json!([]),
        json!(1),
        json!(true),
    ] {
        fs::write(
            workspace.pm_root().join("settings.json"),
            json!({"id_prefix":"sample-","item_format":"toon","context":context}).to_string(),
        )?;
        let error = workspace
            .context_with_global(&ContextOptions::default(), NOW, None)
            .err()
            .ok_or("invalid settings diagnostics require the published CLI")?;
        // proof-behavior
        assert!(
            matches!(error, PmRustError::CommandRefusal { context: ref payload, .. } if payload["code"] == "unsupported_native_context" && payload["field"] == "settings.context")
        );
        // proof-behavior
        assert_eq!(workspace.list(crate::ItemFilter::default())?.count, 1);
        // proof-behavior
        assert_eq!(fs::read(&item_path)?, before);
    }
    Ok(())
}

/// The SDK context read retains custom progress classifications and non-active count boundaries.
#[test]
fn custom_progress_receipts_count_every_configured_progress_item()
-> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    fs::write(
        workspace.pm_root().join("settings.json"),
        json!({"author_default":"fixture","schema":{
            "statuses":[{"id":"working","roles":["blocked"]},{"id":"open","roles":["active"]}],
            "workflow":{"in_progress_status":"working"}
        }})
        .to_string(),
    )?;
    fs::create_dir_all(workspace.pm_root().join("schema"))?;
    fs::write(
        workspace.pm_root().join("schema/workflows.json"),
        json!({"workflow":{"in_progress_status":"working"}}).to_string(),
    )?;
    let row = item("sample-progress", "working");
    let path = workspace.pm_root().join("tasks/sample-progress.toon");
    fs::write(&path, toon_format::encode_default(&row)?)?;
    let before = fs::read(&path)?;
    HISTORY_READS.set(0);
    let result = workspace.context_with_global(
        &ContextOptions {
            no_extension_health: true,
            ..Default::default()
        },
        NOW,
        None,
    )?;
    assert_eq!(HISTORY_READS.get(), 1);
    assert_eq!(result["summary"]["open"], 0);
    assert_eq!(result["summary"]["in_progress"], 1);
    assert_eq!(result["summary"]["returned_focus"]["in_progress"], 1);
    assert_eq!(
        result["summary"]["focus_row_states"]["blocked_fallback"],
        "I"
    );
    let settings_path = workspace.pm_root().join("settings.json");
    let mut settings: Value = serde_json::from_slice(&fs::read(&settings_path)?)?;
    settings["schema"]["statuses"][0]["roles"] = json!(["active"]);
    fs::write(settings_path, settings.to_string())?;
    let active = workspace.context_with_global(
        &ContextOptions {
            no_extension_health: true,
            ..Default::default()
        },
        NOW,
        None,
    )?;
    assert_eq!(active["summary"]["in_progress"], 1);
    assert_eq!(active["summary"]["returned_focus"]["in_progress"], 1);
    assert_eq!(active["summary"]["focus_row_states"]["low_level"], "i");
    assert_eq!(fs::read(path)?, before);
    Ok(())
}
/// Explicit roots isolate SDK fixtures while retaining global scorer refusals and diagnostics.
#[test]
fn context_explicit_global_root() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    let global = tempfile::tempdir()?;
    let extension = global.path().join("extensions/scorer");
    fs::create_dir_all(&extension)?;
    let manifest = extension.join("manifest.json");
    fs::write(
        &manifest,
        json!({"name":"synthetic-scorer","version":"1.0.0","contributions":{"service_overrides":["context_relevance"]}}).to_string(),
    )?;
    assert!(context_extension_boundary(&workspace, None).is_ok());
    assert!(context_extension_boundary(&workspace, Some(global.path().to_path_buf())).is_err());
    for no_extension_health in [false, true] {
        let options = ContextOptions {
            no_extension_health,
            ..Default::default()
        };
        assert!(workspace.context_with_global(&options, NOW, None).is_ok());
        assert!(
            workspace
                .context_with_global(&options, NOW, Some(global.path().to_path_buf()))
                .is_err()
        );
    }
    fs::write(
        &manifest,
        json!({"name":"synthetic-scorer","version":"1.0.0"}).to_string(),
    )?;
    let output = workspace.context_with_global(
        &ContextOptions::default(),
        NOW,
        Some(global.path().to_path_buf()),
    )?;
    assert_eq!(output["extension_health"]["total"], 1);
    let without_global = workspace.context_with_global(&ContextOptions::default(), NOW, None)?;
    assert!(without_global.get("extension_health").is_none());
    Ok(())
}

/// A manifest too large to certify never bypasses the override guard.
#[test]
fn context_refuses_oversized_manifest_overrides() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    let package = workspace.pm_root().join("extensions/scorer");
    fs::create_dir_all(&package)?;
    let path = package.join("manifest.json");
    for content in [
        json!({"description":"x".repeat(1 << 20),"contributions":{"service_overrides":["context_relevance"]}}),
        json!({"description":"x".repeat(1 << 20)}),
    ] {
        fs::write(&path, content.to_string())?;
        for no_extension_health in [false, true] {
            let refused = workspace.context_with_global(
                &ContextOptions {
                    no_extension_health,
                    ..Default::default()
                },
                NOW,
                None,
            );
            assert!(
                refused.is_err(),
                "an unchecked manifest cannot certify ranking"
            );
        }
    }
    fs::remove_file(path)?;
    assert!(
        workspace
            .context_with_global(&ContextOptions::default(), NOW, None)
            .is_ok()
    );
    Ok(())
}

/// Structural ordering handles every lifecycle bucket and optional tiebreak.
#[test]
fn structural_and_signal_ordering() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, lifecycle) = workspace()?;
    for (status, rank) in [
        ("in_progress", 0),
        ("open", 1),
        ("blocked", 2),
        ("draft", 3),
        ("closed", 7),
        ("unknown", 6),
    ] {
        assert_eq!(status_rank(&item("sample", status), &lifecycle), rank);
    }
    assert_eq!(
        optional(&Value::Null, &Value::Null, false),
        std::cmp::Ordering::Equal
    );
    assert!(optional(&Value::Null, &json!(1), false).is_gt());
    assert!(optional(&json!(1), &Value::Null, false).is_lt());
    assert!(optional(&json!(1), &json!(2), false).is_lt());
    assert!(optional(&json!(NOW), &json!("2026-08-23T10:00:00.000Z"), true).is_lt());
    let mut items = Vec::new();
    for (i, risk) in ["critical", "high", "medium", "low", "unknown"]
        .iter()
        .enumerate()
    {
        let mut row = item(
            &format!("sample-{i}"),
            if i == 0 { "in_progress" } else { "open" },
        );
        row["risk"] = json!(risk);
        row["assignee"] = json!(if i == 1 { "fixture" } else { "other" });
        row["deadline"] = json!(if i % 2 == 0 {
            "2026-08-21T10:00:00.000Z"
        } else {
            "2026-08-23T10:00:00.000Z"
        });
        row["parent"] = json!("sample-0");
        row["comments"] = json!([{"text":"evidence"}]);
        row["dependencies"] =
            json!([{"id":"sample-external","kind":"related"},{"id":"","kind":"related"}]);
        items.push(row);
    }
    assert_eq!(
        ranked(
            &workspace,
            &items,
            NOW,
            &lifecycle,
            "fixture",
            &Affinity::default()
        )?
        .len(),
        5
    );
    assert_eq!(
        ranked(&workspace, &[], NOW, &lifecycle, "", &Affinity::default())?.len(),
        0
    );
    assert_eq!(
        ranked(
            &workspace,
            &[item("sample-one", "open")],
            NOW,
            &lifecycle,
            "",
            &Affinity::default()
        )?
        .len(),
        1
    );
    assert_eq!(pack(&[], 100, &BTreeSet::new()).len(), 0);
    assert_eq!(
        pack(
            &items
                .iter()
                .cloned()
                .map(|item| (item, 0.5))
                .collect::<Vec<_>>(),
            1,
            &BTreeSet::new()
        )
        .len(),
        0
    );
    assert_eq!(
        pack(
            &items
                .into_iter()
                .map(|item| (item, 0.5))
                .collect::<Vec<_>>(),
            1000,
            &BTreeSet::new()
        )
        .len(),
        5
    );
    assert_eq!(utc_day("2026-08-22T23:30:00.000-02:00"), "2026-08-23");
    assert_eq!(utc_day("invalid"), "");
    Ok(())
}
/// History recency distinguishes substantive events and falls back to release cohorts.
#[test]
fn recency_evidence() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    let mut row = item("sample-one", "open");
    assert_eq!(recency(&workspace, &row)?, NOW);
    row["release"] = json!("2026.7.1-beta");
    assert_eq!(recency(&workspace, &row)?, "2026-07-01T00:00:00.000Z");
    row["release"] = json!("invalid");
    assert_eq!(recency(&workspace, &row)?, NOW);
    fs::write(
        workspace.pm_root().join("history/sample-one.jsonl"),
        format!(
            "{}\n{}\n{}\n",
            json!({"ts":"2026-08-23T00:00:00.000Z","op":"create","event_class":"substantive"}),
            json!({"ts":"2026-08-24T00:00:00.000Z","op":"update","event_class":"maintenance"}),
            json!({"ts":"2026-08-25T00:00:00.000Z","op":"update","patch":[{"op":"replace","path":"/metadata/updated_at","value":NOW}]})
        ),
    )?;
    assert_eq!(recency(&workspace, &row)?, "2026-08-23T00:00:00.000Z");
    Ok(())
}
/// Forward and inverse blockers preserve canonical identity and terminal resolution.
#[test]
fn blocked_focus_and_descendants() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, _workspace, lifecycle) = workspace()?;
    let mut a = item("sample-a", "open");
    let mut b = item("sample-b", "closed");
    let mut c = item("sample-c", "open");
    a["blocked_by"] = json!(" sample-b ");
    a["dependencies"] =
        json!([{"id":"missing","kind":"blocked_by"},{"id":"sample-b","kind":"related"}]);
    c["dependencies"] = json!([{"id":"sample-a","kind":"blocks"}]);
    assert_eq!(
        blockers(&a, &[a.clone(), b.clone(), c.clone()], &lifecycle),
        vec!["missing", "sample-c"]
    );
    b["parent"] = json!("sample-a");
    c["parent"] = json!("sample-b");
    assert!(container(
        "sample-a",
        &[a.clone(), b.clone(), c.clone()],
        &lifecycle
    ));
    c["status"] = json!("closed");
    a["parent"] = json!("sample-c");
    a["status"] = json!("closed");
    assert!(!container(
        "sample-a",
        &[a.clone(), b.clone(), c.clone()],
        &lifecycle
    ));
    assert!(!container("missing", &[a.clone()], &lifecycle));
    a["blocked_by"] = json!("no-active-blocker");
    let marked = BTreeSet::from(["sample-a".to_owned()]);
    let focused = focus(&a, &[a.clone()], &marked, &lifecycle);
    assert_eq!(focused["blocked"], true);
    assert_eq!(
        focus(&a, &[a.clone()], &BTreeSet::new(), &lifecycle).get("blocked"),
        None
    );
    Ok(())
}
/// Default agenda caps before terminal filtering and emits compact focus references.
#[test]
fn future_agenda_rows() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, _workspace, lifecycle) = workspace()?;
    let mut a = item("sample-a", "open");
    a["deadline"] = json!("2026-08-23T10:00:00.000Z");
    a["reminders"] = json!([{"at":"2026-08-21T10:00:00.000Z","text":"past"},{"at":"2026-08-23T10:00:00.000Z","text":"future"}]);
    a["events"] = json!([{"start_at":"2026-08-23T10:00:00.000Z","title":"Scheduled","all_day":false,"timezone":"UTC"}]);
    let mut closed = a.clone();
    closed["id"] = json!("sample-closed");
    closed["status"] = json!("closed");
    for ids in [BTreeSet::new(), BTreeSet::from(["sample-a".to_owned()])] {
        let (summary, rows) = agenda(&[a.clone(), closed.clone()], &ids, NOW, 10, &lifecycle);
        assert_eq!(rows.len(), 3);
        assert_eq!(summary["scheduled"], 1);
        assert_eq!(summary["deadlines"], 1);
        assert_eq!(summary["reminders"], 1);
    }
    assert_eq!(
        agenda(&[a], &BTreeSet::new(), NOW, 0, &lifecycle).1.len(),
        0
    );
    Ok(())
}

/// Brief contexts preserve read-only storage and explicitly reject deferred data boundaries.
#[test]
fn context_api_boundaries() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _lifecycle) = workspace()?;
    for options in [
        ContextOptions {
            no_extension_health: true,
            ..Default::default()
        },
        ContextOptions {
            no_extension_health: true,
            limit: Some("0".to_owned()),
            ..Default::default()
        },
        ContextOptions {
            no_tags: true,
            no_extension_health: true,
            limit: Some("1".to_owned()),
            token_budget: Some("1600".to_owned()),
            ..Default::default()
        },
    ] {
        assert_eq!(
            workspace.context_with_global(&options, NOW, None)?["depth"],
            "brief"
        );
    }
    for (depth, limit, budget) in [
        ("bad", None, None),
        ("brief", Some("-1"), None),
        ("brief", None, Some("0")),
    ] {
        assert!(
            workspace
                .context_with_global(
                    &ContextOptions {
                        depth: Some(depth.to_owned()),
                        limit: limit.map(ToString::to_string),
                        token_budget: budget.map(ToString::to_string),
                        no_extension_health: true,
                        ..Default::default()
                    },
                    NOW,
                    None
                )
                .is_err()
        );
    }
    let mut blocked = item("sample-blocked", "blocked");
    blocked["blocked_by"] = json!("missing");
    fs::write(
        workspace.pm_root().join("tasks/sample-blocked.toon"),
        toon_format::encode_default(&blocked)?,
    )?;
    let result = workspace.context_with_global(
        &ContextOptions {
            no_extension_health: true,
            ..Default::default()
        },
        NOW,
        None,
    )?;
    assert_eq!(result["blocked_fallback"].as_array().map(Vec::len), Some(1));
    assert_eq!(result["summary"]["returned_focus"]["blocked"], 1);
    blocked["events"] = json!([{"start_at":NOW}]);
    fs::write(
        workspace.pm_root().join("tasks/sample-blocked.toon"),
        toon_format::encode_default(&blocked)?,
    )?;
    assert!(
        workspace
            .context_with_global(
                &ContextOptions {
                    no_extension_health: true,
                    ..Default::default()
                },
                NOW,
                None
            )
            .is_ok()
    );
    blocked["events"] = json!([{"start_at":NOW,"recurrence":{"freq":"daily"}}]);
    fs::write(
        workspace.pm_root().join("tasks/sample-blocked.toon"),
        toon_format::encode_default(&blocked)?,
    )?;
    assert!(
        workspace
            .context_with_global(&ContextOptions::default(), NOW, None)
            .is_ok()
    );
    fs::remove_file(workspace.pm_root().join("tasks/sample-blocked.toon"))?;
    Ok(())
}

/// Deep reads expose descendant completion, compact activity and bounded section projections.
#[test]
fn deep_sections_preserve_relationships_and_evidence() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    let mut parent = item("sample-parent", "in_progress");
    parent["type"] = json!("Epic");
    parent["files"] = json!([{"path":"src/lib.rs"},{"path":"src/main.rs"}]);
    parent["tests"] = json!([{"command":"cargo test"}]);
    parent["comments"] = json!([{"text":"Retained count","author":"fixture","created_at":NOW}]);
    let mut child = item("sample-child", "open");
    child["parent"] = json!("sample-parent");
    child["files"] = json!([{"path":"src/lib.rs"}]);
    child["test_runs"] = json!([{"run_id":"synthetic-run","kind":"test","status":"failed","started_at":NOW,"finished_at":NOW,"recorded_at":NOW,"passed":2,"failed":1,"skipped":3}]);
    child["assignee"] = json!("fixture");
    child["updated_at"] = json!("2026-08-01T00:00:00.000Z");
    let mut done = item("sample-done", "closed");
    done["parent"] = json!("sample-parent");
    let mut blocked = item("sample-blocked", "blocked");
    blocked["parent"] = json!("sample-parent");
    blocked["blocked_by"] = json!("sample-child");
    for row in [parent, child, done, blocked] {
        fs::write(
            workspace
                .pm_root()
                .join(format!("tasks/{}.toon", text(&row, "id"))),
            toon_format::encode_default(&row)?,
        )?;
    }
    fs::write(
        workspace.pm_root().join("history/sample-deleted.jsonl"),
        format!(
            "{}\n",
            json!({"ts":NOW,"op":"create","author":"fixture","message":"Retained evidence"})
        ),
    )?;
    let result = workspace.context_with_global(
        &ContextOptions {
            depth: Some("deep".to_owned()),
            ..Default::default()
        },
        NOW,
        None,
    )?;
    assert_eq!(result["high_level"][0]["children_total"], 3);
    assert_eq!(result["high_level"][0]["children_closed"], 1);
    assert_eq!(result["high_level"][0]["completion_pct"], 33);
    assert_eq!(result["hierarchy"][0]["children_blocked"], 1);
    assert_eq!(result["progress"][0]["blocked"], 1);
    assert_eq!(result["files"][0]["references"], 2);
    assert_eq!(
        result["tests"]["recent_runs"],
        json!({"passed":2,"failed":1,"skipped":3})
    );
    assert_eq!(result["activity"], json!([]));
    assert_eq!(result["staleness"][0]["id"], "sample-child");
    assert_eq!(result["omission_receipt"]["has_omissions"], false);
    for depth in ["standard", "deep", "full"] {
        for limit in ["0", "1", "10"] {
            let bounded = workspace.context_with_global(
                &ContextOptions {
                    depth: Some(depth.to_owned()),
                    limit: Some(limit.to_owned()),
                    no_tags: true,
                    ..Default::default()
                },
                NOW,
                None,
            )?;
            assert_eq!(bounded["depth"], depth);
            assert!(
                bounded["low_level"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .all(|row| row.get("tags").is_none())
            );
        }
    }
    Ok(())
}

/// Ranked continuation tolerates removed rows with positions and refuses unanchored cursors.
#[test]
fn context_producer_cursor_boundaries() -> Result<(), Box<dyn std::error::Error>> {
    use base64::Engine as _;
    let (_root, workspace, _) = workspace()?;
    for id in ["sample-a", "sample-b", "sample-c"] {
        fs::write(
            workspace.pm_root().join(format!("tasks/{id}.toon")),
            toon_format::encode_default(&item(id, "open"))?,
        )?;
    }
    let options = ContextOptions {
        limit: Some("1".to_owned()),
        no_extension_health: true,
        ..Default::default()
    };
    let first = workspace.context_with_global(&options, NOW, None)?;
    let raw = first["next_cursor"].as_str().ok_or("producer cursor")?;
    let mut cursor: Value =
        serde_json::from_slice(&base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(raw)?)?;
    let second = workspace.context_with_global(
        &ContextOptions {
            after: Some(raw.to_owned()),
            ..options.clone()
        },
        NOW,
        None,
    )?;
    assert_ne!(first["low_level"][0]["id"], second["low_level"][0]["id"]);
    assert_eq!(second["continuation_contract"]["metadata"], "reference");
    assert_eq!(second["has_more"], true);
    assert!(second.get("now").is_none());
    let unbounded = workspace.context_with_global(
        &ContextOptions {
            after: Some(raw.to_owned()),
            no_extension_health: true,
            ..Default::default()
        },
        NOW,
        None,
    )?;
    assert_eq!(unbounded["low_level"].as_array().map(Vec::len), Some(2));
    assert_eq!(unbounded["has_more"], false);
    cursor["after_id"] = json!("removed");
    for position in [0, 100] {
        cursor["after_index"] = json!(position);
        let result = workspace.context_with_global(
            &ContextOptions {
                after: Some(crate::pagination::encode(&cursor)),
                ..options.clone()
            },
            NOW,
            None,
        )?;
        assert_eq!(
            result["low_level"].as_array().map(Vec::len),
            Some(usize::from(position == 0))
        );
    }
    cursor
        .as_object_mut()
        .map(|cursor| cursor.shift_remove("after_index"));
    for raw in [crate::pagination::encode(&cursor), "bad".to_owned()] {
        assert!(
            workspace
                .context_with_global(
                    &ContextOptions {
                        after: Some(raw),
                        ..options.clone()
                    },
                    NOW,
                    None
                )
                .is_err()
        );
    }
    Ok(())
}

/// Disabled extension policy is inert; enabled trust or policy modes remain explicit boundaries.
#[test]
fn context_disabled_extension_policy() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    let path = workspace.pm_root().join("extensions/fixture");
    fs::create_dir_all(&path)?;
    fs::write(path.join("entry.js"), "export {};")?;
    fs::write(path.join("manifest.json"),json!({"name":"fixture","version":"1.0.0","entry":"entry.js","priority":1,"capabilities":["commands"],"pm_min_version":"2026.8.1"}).to_string())?;
    for (mode, trust, accepted) in [
        ("off", "off", true),
        ("off", "warn", false),
        ("warn", "off", false),
    ] {
        let settings = json!({"extensions":{"policy":{"mode":mode,"trust_mode":trust}}});
        assert_eq!(
            fixture_extension_health(&workspace, &settings, None).is_ok(),
            accepted
        );
    }
    assert!(
        fixture_extension_health(
            &workspace,
            &json!({"extensions":{"unknown_control":true}}),
            None
        )
        .is_err()
    );
    // Keep the rejection one patch beyond the pinned CLI on each refresh.
    let (series, release_day) = crate::COMPATIBLE_PM_VERSION
        .rsplit_once('.')
        .ok_or("version")?;
    let future = format!("{series}.{}", release_day.parse::<u64>()? + 1);
    for (minimum, accepted) in [
        (json!("2026.10.14"), true),
        (json!("2026.8.1"), true),
        (json!("2026.12.6"), true),
        (json!(crate::COMPATIBLE_PM_VERSION), true),
        (json!(future), false),
        (json!("2026.10"), false),
        (json!("2026.10.14.1"), false),
        (json!("2026.08.1"), false),
        (json!("^2026.8.1"), false),
        (json!(true), false),
        (json!(null), true),
    ] {
        let manifest =
            json!({"name":"fixture","version":"1.0.0","entry":"entry.js","pm_min_version":minimum});
        fs::write(path.join("manifest.json"), manifest.to_string())?;
        assert_eq!(
            fixture_extension_health(&workspace, &json!({}), None).is_ok(),
            accepted
        );
    }
    for (key, value, ready) in [
        ("priority", json!(null), true),
        ("priority", json!(1.5), false),
        ("priority", json!("1"), false),
        ("capabilities", json!(null), true),
        ("capabilities", json!("commands"), false),
        ("capabilities", json!([1]), false),
    ] {
        let mut manifest = json!({"name":"fixture","version":"1.0.0","entry":"entry.js"});
        manifest[key] = value;
        fs::write(path.join("manifest.json"), manifest.to_string())?;
        let health = fixture_extension_health(&workspace, &json!({}), None)?.ok_or("health")?;
        assert_eq!(
            health["packages"][0]["status"],
            if ready { "ok" } else { "degraded" }
        );
    }
    Ok(())
}

/// Workspace settings select each optional section independently and control completion enrichment.
#[test]
fn context_settings_select_each_optional_section() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    let mut parent = item("sample-parent", "open");
    parent["type"] = json!("Epic");
    let mut child = item("sample-child", "open");
    child["parent"] = json!("sample-parent");
    for row in [parent, child] {
        fs::write(
            workspace
                .pm_root()
                .join(format!("tasks/{}.toon", text(&row, "id"))),
            toon_format::encode_default(&row)?,
        )?;
    }
    for selected in sections::NAMES.into_iter().chain([""]) {
        let enabled: BTreeMap<_, _> = sections::NAMES
            .into_iter()
            .map(|name| (name, name == selected))
            .collect();
        fs::write(workspace.pm_root().join("settings.json"),json!({"author_default":"fixture","context":{"default_depth":"deep","activity_limit":2,"sections":enabled}}).to_string())?;
        let result = workspace.context_with_global(
            &ContextOptions {
                no_extension_health: true,
                ..Default::default()
            },
            NOW,
            None,
        )?;
        assert_eq!(
            result["sections_included"].as_array().map(Vec::len),
            Some(usize::from(!selected.is_empty()))
        );
        assert_eq!(
            result["high_level"][0].get("children_total").is_some(),
            matches!(
                selected,
                "hierarchy"
                    | "progress"
                    | "blockers"
                    | "recently_created"
                    | "unparented"
                    | "staleness"
            )
        );
    }
    Ok(())
}

/// Invalid derived caches warn while supported static extension diagnostics remain bounded.
#[test]
fn context_cache_and_extension_boundaries() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    let runtime = workspace.pm_root().join("runtime");
    fs::create_dir_all(&runtime)?;
    let path = runtime.join("context-signals-context.json");
    let snapshot = json!({"format_version":3,"signal_set_version":3,"source":"derived_index",
    "source_cursor":"one","generated_at":NOW,"recency_evidence_fingerprint":"bad",
    "items":[{"id":"sample-one","signals":{"recency":1},"signal_provenance":{
        "recency":{"source":"substantive_history","coordinate":NOW,"history_op":"update","event_class":"substantive"}
    }}]});
    for (pointer, value) in [
        ("/format_version", json!(99)),
        ("/signal_set_version", json!(2)),
        ("/source_cursor", json!(" ")),
        ("/generated_at", json!("broken")),
        ("/source", json!("unknown")),
        ("/items", json!(null)),
        (
            "/items",
            json!([snapshot["items"][0], snapshot["items"][0]]),
        ),
        ("/items/0/id", json!(" ")),
        ("/items/0/signals", json!({"unknown":1})),
        ("/items/0/signals/recency", json!("1")),
        ("/items/0/signals/recency", json!(1.1)),
        ("/items/0/signal_provenance", Value::Null),
        ("/items/0/signal_provenance/recency/coordinate", Value::Null),
        ("/items/0/signal_provenance/recency/coordinate", json!("x")),
        (
            "/items/0/signal_provenance/recency/coordinate",
            json!("9999-12-31T23:59:59-01:00"),
        ),
        (
            "/items/0/signal_provenance/recency/source",
            json!("unknown"),
        ),
        (
            "/items/0/signal_provenance/recency",
            json!({
                "source":"substantive_history","coordinate":NOW,"event_class":"maintenance"
            }),
        ),
        (
            "/items/0/signal_provenance/recency",
            json!({"source":"substantive_history","coordinate":NOW,"history_op":1}),
        ),
        (
            "/items/0/signal_provenance/recency",
            json!({"source":"created_at","coordinate":NOW,"event_class":"substantive"}),
        ),
        (
            "/items/0/signal_provenance/recency",
            json!({"source":"created_at","coordinate":NOW,"history_op":"update"}),
        ),
    ] {
        let mut invalid = snapshot.clone();
        *invalid.pointer_mut(pointer).ok_or("cache fixture member")? = value;
        fs::write(&path, serde_json::to_vec(&invalid)?)?;
        let context = workspace.context_with_global(&ContextOptions::default(), NOW, None)?;
        assert_eq!(context["warnings"], json!(["context_signal_store_invalid"]));
    }
    fs::write(&path, "not JSON")?;
    let context = workspace.context_with_global(&ContextOptions::default(), NOW, None)?;
    assert_eq!(context["warnings"], json!(["context_signal_store_invalid"]));
    fs::remove_file(&path)?;
    fs::create_dir(&path)?;
    let context = workspace.context_with_global(&ContextOptions::default(), NOW, None)?;
    assert_eq!(context["warnings"], json!(["context_signal_store_invalid"]));
    fs::remove_dir(&path)?;
    fs::write(&path, "null")?;
    let context = workspace.context_with_global(&ContextOptions::default(), NOW, None)?;
    assert!(context.get("warnings").is_none());
    fs::remove_file(&path)?;
    let extensions = workspace.pm_root().join("extensions");
    fs::create_dir_all(extensions.join("good"))?;
    fs::write(
        extensions.join("good/manifest.json"),
        r#"{"name":"fixture-extension","version":"1.0.0","entry":"entry.js"}"#,
    )?;
    fs::write(extensions.join("good/entry.js"), "export {};")?;
    assert!(fixture_extension_health(&workspace, &json!({}), None)?.is_some());
    fs::create_dir(extensions.join("bad"))?;
    fs::write(extensions.join("file"), "not a directory")?;
    assert!(fixture_extension_health(&workspace, &json!({}), None)?.is_some());
    #[cfg(unix)]
    {
        let outside = workspace.pm_root().join("ignored-extension");
        fs::create_dir(&outside)?;
        fs::write(
            outside.join("manifest.json"),
            r#"{"contributions":{"service_overrides":["context_relevance"]}}"#,
        )?;
        std::os::unix::fs::symlink(outside, extensions.join("linked"))?;
    }
    assert!(context_extension_boundary(&workspace, None).is_ok());
    Ok(())
}

/// Trusted feedback and semantic claims affect ranking and required identity admission.
#[test]
fn session_and_usage_affinity() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, lifecycle) = workspace()?;
    let identity = crate::AuthorIdentity::resolve(None, Some("fixture"), &BTreeMap::new());
    let runtime = workspace.pm_root().join("runtime");
    fs::create_dir_all(&runtime)?;
    assert!(affinity(&workspace, &identity, NOW).claims.is_empty());
    let key = format!(
        "author-{}",
        &crate::history::sha256_digest(b"fixture")[..24]
    );
    let session = json!({"semantic_attribution":{key:{"role":"implementer","confidence":"high","topic":"fixture","rule_version":"v2","active_item_ids":["sample-a"],"focused_item_id":"sample-b","evidence":["lineage:sample-parent","other"]}}});
    fs::write(runtime.join("session.json"), serde_json::to_vec(&session)?)?;
    let events = [
        json!({"kind":"serve","schema_version":2,"serve_id":"serve-one","author":"fixture","at":"2026-08-21T10:00:00.000Z","rows":[{"id":"sample-a"},{"id":"not-delivered"}]}),
        json!({"kind":"delivery","schema_version":2,"serve_id":"serve-one","author":"fixture","at":"2026-08-21T10:00:00.000Z","delivered_item_ids":["sample-a"]}),
        json!({"kind":"touch","author":"fixture","item_id":"sample-a","at":"2026-08-21T11:00:00.000Z"}),
        json!({"kind":"serve","schema_version":2,"serve_id":"unconfirmed","author":"fixture","at":"2026-08-21T10:00:00.000Z","rows":[{"id":"sample-b"}]}),
    ];
    fs::write(
        runtime.join("context-usage.jsonl"),
        events.iter().fold(String::new(), |mut text, event| {
            use std::fmt::Write;
            let _ = writeln!(text, "{event}");
            text
        }),
    )?;
    let affinity = affinity(&workspace, &identity, NOW);
    assert_eq!(affinity.claims.len(), 3);
    if std::env::var("PM_CONTEXT_USAGE_DISABLED").as_deref() == Ok("1") {
        assert!(affinity.usage.is_empty());
        return Ok(());
    }
    assert_eq!(affinity.usage.get("sample-a"), Some(&1.0));
    let rows = vec![item("sample-a", "open"), item("sample-b", "open")];
    assert_eq!(
        ranked(&workspace, &rows, NOW, &lifecycle, "fixture", &affinity)?.len(),
        2
    );
    let candidates = vec![
        (item("required", "open"), 0.01),
        (item("optional", "open"), 1.0),
    ];
    let required = BTreeSet::from(["required".to_owned()]);
    assert_eq!(pack(&candidates, 15, &required)[0]["id"], "required");
    assert!(pack(&candidates, 1, &required).is_empty());
    let output = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "orientation_context::tests::session_and_usage_affinity",
        ])
        .env("PM_CONTEXT_USAGE_DISABLED", "1")
        .output()?;
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed;"));
    Ok(())
}

/// Populated context retains inherited tags, static diagnostics and optional cursor controls.
#[test]
fn inherited_tags_and_extension_context() -> Result<(), Box<dyn std::error::Error>> {
    const CHILD: &str = "PM_RUST_CONTEXT_STATIC_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let global = tempfile::tempdir()?;
        let output = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "orientation_context::tests::inherited_tags_and_extension_context",
            ])
            .env(CHILD, "1")
            .env("PM_GLOBAL_PATH", global.path())
            .output()?;
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed;"));
        return Ok(());
    }
    let (_root, workspace, _) = workspace()?;
    let mut parent = item("sample-parent", "open");
    parent["type"] = json!("Feature");
    parent["tags"] = json!(["shared"]);
    let mut child = item("sample-child", "open");
    child["parent"] = json!("sample-parent");
    child["tags"] = json!(["shared"]);
    child["events"] = json!([{"start_at":NOW,"timezone":"UTC"}]);
    for row in [&parent, &child] {
        fs::write(
            workspace
                .pm_root()
                .join(format!("tasks/{}.toon", text(row, "id"))),
            toon_format::encode_default(row)?,
        )?;
    }
    let fitting = workspace.context_with_global(
        &ContextOptions {
            limit: Some("10".to_owned()),
            ..Default::default()
        },
        NOW,
        None,
    )?;
    assert!(fitting.get("next_cursor").is_none());
    assert!(fitting.get("extension_health").is_none());
    let extension = workspace.pm_root().join("extensions/fixture");
    fs::create_dir_all(&extension)?;
    fs::write(
        extension.join("manifest.json"),
        r#"{"name":"fixture","version":"1.0.0","entry":"entry.js"}"#,
    )?;
    fs::write(extension.join("entry.js"), "export {};")?;
    let result = workspace.context_with_global(&ContextOptions::default(), NOW, None)?;
    assert_eq!(result["low_level"][0]["tags_inherited"], "sample-parent");
    assert!(result["extension_health"]["packages"].is_array());
    let limited = workspace.context_with_global(
        &ContextOptions {
            limit: Some("1".to_owned()),
            ..Default::default()
        },
        NOW,
        None,
    )?;
    assert!(limited["next_cursor"].is_string());
    fs::write(
        extension.join("manifest.json"),
        r#"{"name":"fixture","version":"1.0.0","entry":"entry.js","contributions":{}}"#,
    )?;
    let error = workspace
        .context_with_global(&ContextOptions::default(), NOW, None)
        .err()
        .ok_or("expected extension refusal")?;
    assert!(
        error.to_string().contains("nonminimal manifests"),
        "{error}"
    );
    child["events"] = json!([{"start_at":NOW,"timezone":"Europe/Paris"}]);
    fs::write(
        workspace.pm_root().join("tasks/sample-child.toon"),
        toon_format::encode_default(&child)?,
    )?;
    fs::write(
        extension.join("manifest.json"),
        r#"{"name":"fixture","version":"1.0.0","entry":"entry.js"}"#,
    )?;
    let result = workspace.context_with_global(&ContextOptions::default(), NOW, None)?;
    assert_eq!(result["agenda"]["events"][0]["date"], "2026-08-22");
    Ok(())
}

/// Weekly recurrence preserves exclusions, past counts, UTC duration and published expansion caps.
#[test]
fn weekly_calendar_contract() {
    assert_eq!(
        event_dates(&json!({"start_at":NOW,"recurrence":{"freq":"weekly"}}), NOW).len(),
        53
    );
    assert_eq!(recurrence_summary(&json!({"freq":"weekly"})), "freq=weekly");
    let mut event = json!({"start_at":"2026-08-19T10:00:00.000Z","end_at":"2026-08-19T10:30:00.000Z","recurrence":{"freq":"weekly","by_weekday":["fri","mon","wed"],"count":3}});
    assert_eq!(event_dates(&event, NOW), vec!["2026-08-24T10:00:00.000Z"]);
    event["recurrence"]["exdates"] = json!(["2026-08-24T12:00:00.000+02:00"]);
    assert_eq!(event_dates(&event, NOW), vec!["2026-08-26T10:00:00.000Z"]);
    event["recurrence"]["until"] = json!("2026-08-25T00:00:00.000Z");
    assert!(event_dates(&event, NOW).is_empty());
    event["recurrence"]["by_month_day"] = json!([26]);
    assert!(event_dates(&event, NOW).is_empty());
    assert_eq!(
        event_end(&event, "2026-08-26T10:00:00.000Z"),
        "2026-08-26T10:30:00.000Z"
    );
    assert_eq!(event_end(&json!({}), NOW), Value::Null);
    assert_eq!(event_dates(&json!({"start_at":NOW}), NOW), vec![NOW]);
    assert!(
        event_dates(
            &json!({"start_at":"invalid","recurrence":{"freq":"weekly"}}),
            NOW
        )
        .is_empty()
    );
    assert!(event_dates(&event, "invalid").is_empty());
    // Since 2026.12.26 the published calendar expands a series from the window's
    // index, so a weekly series that began in 1900 still reaches the window.
    let far_past = event_dates(
        &json!({"start_at":"1900-01-01T00:00:00.000Z","recurrence":{"freq":"weekly"}}),
        NOW,
    );
    assert!(!far_past.is_empty());
    assert!(far_past.iter().all(|at| at.as_str() >= NOW));
    assert!(
        event_dates(
            &json!({"start_at":NOW,"recurrence":{"freq":"weekly","by_weekday":["unknown"]}}),
            NOW
        )
        .is_empty()
    );
    let large = json!({"start_at":NOW,"recurrence":{"freq":"weekly","interval":1_000_000_000_000_000_000u64}});
    assert_eq!(event_dates(&large, NOW), vec![NOW]);
    assert_eq!(recurrence_summary(&Value::Null), Value::Null);
    assert_eq!(
        recurrence_summary(
            &json!({"freq":"weekly","interval":2,"count":3,"until":NOW,"by_weekday":["fri","mon"],"by_month_day":[20,1],"exdates":["b","a"]})
        ),
        format!(
            "freq=weekly,interval=2,count=3,until={NOW},by_weekday=mon|fri,by_month_day=1|20,exdates=a|b"
        )
    );
    assert_eq!(weekday_index("unknown"), None);
}

/// Pins UTC candidate selection and byte spelling independently of agenda rendering.
#[test]
#[allow(clippy::too_many_lines)]
fn recurring_calendar_boundaries() {
    let occurrences = |start, rule| event_dates(&json!({"start_at":start,"recurrence":rule}), NOW);
    assert_eq!(
        occurrences(
            "2026-08-19T10:00:00.000Z",
            json!({
                "freq":"daily","interval":2,"count":3,"until":"2026-08-27T10:00:00.000Z",
                "exdates":["2026-08-21T12:00:00.000+02:00"]
            })
        ),
        ["2026-08-23T10:00:00.000Z", "2026-08-25T10:00:00.000Z"]
    );
    assert_eq!(
        occurrences(
            "2026-08-23T00:15:00.000+05:30",
            json!({
                "freq":"daily","count":2,"exdates":["2026-08-22T18:45:00.000Z"]
            })
        ),
        // The excluded instant is the series start itself; it is compared by instant.
        ["2026-08-23T18:45:00.000Z", "2026-08-24T18:45:00.000Z"]
    );
    assert_eq!(
        occurrences(
            "2026-08-19T10:00:00.000Z",
            json!({
                "freq":"daily","by_weekday":["wed","fri","sun"],"by_month_day":[19,21,22,23],
                "until":"2026-08-26T10:00:00.000Z"
            })
        ),
        ["2026-08-23T10:00:00.000Z"]
    );
    assert_eq!(
        occurrences(
            "2026-08-31T12:30:00.000Z",
            json!({
                "freq":"monthly","by_month_day":[31,30,31],"count":4,
                "exdates":["2026-10-30T12:30:00.000Z"]
            })
        ),
        [
            "2026-08-31T12:30:00.000Z",
            "2026-09-30T12:30:00.000Z",
            "2026-10-31T12:30:00.000Z",
            "2026-11-30T12:30:00.000Z"
        ]
    );
    assert_eq!(
        occurrences(
            "2026-08-31T12:30:00.000Z",
            json!({"freq":"monthly","interval":2,"count":4})
        ),
        [
            "2026-08-31T12:30:00.000Z",
            "2026-10-31T12:30:00.000Z",
            "2026-12-31T12:30:00.000Z"
        ]
    );
    assert_eq!(
        event_dates(&json!({"start_at":"2028-08-23T10:00:00.000Z"}), NOW),
        ["2028-08-23T10:00:00.000Z"]
    );
    let leap = json!({"start_at":"2024-02-29T04:30:00.000Z","recurrence":{"freq":"yearly","interval":2,"count":2}});
    assert_eq!(
        event_dates(&leap, "2027-08-22T10:00:00.000Z"),
        ["2028-02-29T04:30:00.000Z"]
    );
    assert_eq!(
        occurrences(
            "2024-02-29T04:30:00.000Z",
            json!({"freq":"yearly","count":4,"by_month_day":[28,29]})
        ),
        ["2027-02-28T04:30:00.000Z"]
    );
    // A daily series that began before the window is expanded from the window's index.
    assert!(!occurrences("2023-11-26T10:00:00.000Z", json!({"freq":"daily"})).is_empty());
    let far_past_daily = occurrences("2023-11-27T10:00:00.000Z", json!({"freq":"daily"}));
    // The window, not the series start, bounds the expansion: one occurrence per day
    // through the year after the window start.
    assert_eq!(far_past_daily.len(), 365);
    assert_eq!(far_past_daily.first(), Some(&NOW.to_owned()));
    assert_eq!(
        far_past_daily.last(),
        Some(&"2027-08-21T10:00:00.000Z".to_owned())
    );
    assert!(occurrences("2027-08-22T10:00:00.000Z", json!({"freq":"daily"})).is_empty());
    assert_eq!(
        occurrences("2027-08-22T09:59:59.999Z", json!({"freq":"daily"})),
        ["2027-08-22T09:59:59.999Z"]
    );
    // Instants compare by when they are, whatever their spelling.
    assert_eq!(
        occurrences(
            "2026-08-23T10:00:00Z",
            json!({"freq":"weekly","until":"2026-08-23T10:00:00Z"})
        ),
        ["2026-08-23T10:00:00.000Z"]
    );
    assert!(
        occurrences(
            NOW,
            json!({"freq":"monthly","interval":90_000_000,"count":2})
        )
        .len()
            == 1
    );
    assert_eq!(occurrences(NOW, json!({"freq":"daily","until":NOW})), [NOW]);
    assert_eq!(
        occurrences(
            "2026-08-23T00:15:00.000+05:30",
            json!({
                "freq":"daily","until":"2026-08-22T18:45:00.000Z"
            })
        ),
        ["2026-08-23T00:15:00.000+05:30"]
    );
    // A yearly series counts whole years up to the window, and a month whose first
    // occurrence is written with an offset still uses up its count.
    assert_eq!(
        occurrences("2025-09-01T09:00:00.000Z", json!({"freq":"yearly"})),
        ["2026-09-01T09:00:00.000Z"]
    );
    assert!(
        occurrences(
            "2026-08-02T00:15:00.000+05:30",
            json!({"freq":"monthly","count":1})
        )
        .is_empty()
    );
    assert_eq!(
        occurrences(
            NOW,
            json!({"freq":"weekly","by_weekday":["sat","sun"],"interval":0})
        )
        .len(),
        1000
    );
    // The published calendar keeps the years 0 to 99 as they are.
    assert_eq!(
        event_dates(
            &json!({"start_at":"0050-08-22T10:00:00.000Z","recurrence":{"freq":"yearly"}}),
            "0060-01-01T00:00:00.000Z"
        ),
        ["0060-08-22T10:00:00.000Z"]
    );
    let ancient = "0050-08-22T10:00:00.000Z";
    let rule = json!({"start_at":ancient,"recurrence":{"freq":"yearly","count":1}});
    // A counted simple rule counts from the window's index (50 years before the
    // window), so this single occurrence lies before it.
    assert!(event_dates(&rule, "0100-08-22T10:00:00.000Z").is_empty());
    let rule = json!({"start_at":ancient,"recurrence":{"freq":"monthly","count":1}});
    // The same counted rule, monthly, is likewise exhausted before the window.
    assert!(event_dates(&rule, "1950-08-22T10:00:00.000Z").is_empty());
}

/// The published calendar takes its cap before removing terminal rows.
#[test]
fn recurring_calendar_closed_slot() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, _workspace, lifecycle) = workspace()?;
    let mut closed = item("sample-closed", "closed");
    closed["events"] = json!([{"start_at":NOW,"recurrence":{"freq":"monthly","count":1}}]);
    let mut open = item("sample-open", "open");
    open["events"] = json!([{"start_at":"2026-08-23T10:00:00.000Z"}]);
    let (_, rows) = agenda(&[closed, open], &BTreeSet::new(), NOW, 1, &lifecycle);
    assert!(rows.is_empty());
    Ok(())
}

/// An occurrence at the start of the window belongs to it, however its time is written.
#[test]
fn agenda_keeps_an_offset_occurrence_at_the_window_start() -> Result<(), Box<dyn std::error::Error>>
{
    let (_root, _workspace, lifecycle) = workspace()?;
    let mut open = item("sample-open", "open");
    let start = "2026-08-22T05:00:00.000-05:00";
    open["events"] = json!([{"start_at":start,"recurrence":{"freq":"daily"}}]);
    let (_, rows) = agenda(&[open], &BTreeSet::new(), NOW, 1, &lifecycle);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["at"], start);
    Ok(())
}

/// Omits items whose deadline or reminders the published reader rejects.
#[test]
fn schedule_validation() -> Result<(), Box<dyn std::error::Error>> {
    for (schedule, valid) in [
        (json!({}), true),
        (json!({"deadline":"Sun, 23 Aug 2026 10:00:00 GMT"}), true),
        (json!({"deadline":null}), false),
        (json!({"deadline":"2026-08-23X10:00:00Z"}), false),
        (json!({"deadline":" 2026-08-31 "}), true),
        (json!({"deadline":" Mon, 31 Aug 2026 10:00:00 GMT "}), true),
        (json!({"deadline":" 2026-08-31T10:00:00.000Z "}), false),
        (json!({"deadline":" 2026-08-31t10:00:00.000z "}), false),
        (json!({"deadline":" +002026-08-31T10:00:00.000Z "}), false),
        (json!({"deadline":" Tue, 27 OCT 2026 09:00:00 GMT "}), true),
        (json!({"deadline":" 2026-08-31 10:00 "}), true),
        (json!({"deadline":" 2026-08-31,10:00:00Z "}), true),
        (json!({"deadline":" 2026-08-31:10:00:00Z "}), false),
        (json!({"deadline":"2026-08-31:10:00:00Z "}), true),
        (json!({"deadline":"2026-08-31:10:00:00Z \u{2028}"}), false),
        (json!({"deadline":"2026-08-31\u{2029}"}), false),
        (json!({"deadline":" \u{2028}2026-08-31"}), false),
        (json!({"deadline":"\u{2028} 2026-08-31 10:00"}), true),
        (json!({"deadline":"2026-08-31\u{a0}"}), true),
        (json!({"deadline":" 2026-08-31;10:00:00Z "}), true),
        (json!({"deadline":"\u{feff}2026-08-31,10:00:00"}), true),
        (json!({"deadline":"\u{85}2026-08-31"}), false),
        (json!({"reminders":[{"at":NOW,"text":"\u{feff}"}]}), false),
        (json!({"reminders":[{"at":NOW,"text":"\u{85}"}]}), true),
        (json!({"reminders":null}), false),
        (json!({"reminders":[{"at":"invalid","text":"x"}]}), false),
        (json!({"reminders":[{"at":NOW,"text":" "}]}), false),
        (json!({"events":[{"start_at":"invalid"}]}), false),
    ] {
        let mut schedule = schedule.as_object().cloned().ok_or("schedule object")?;
        assert_eq!(
            normalize_context_schedule(&mut schedule).is_some(),
            valid,
            "{schedule:?}"
        );
    }
    let mut padded = json!({"reminders":[{"at":NOW,"text":" Call "}]});
    normalize_context_schedule(padded.as_object_mut().ok_or("schedule object")?);
    assert_eq!(padded["reminders"][0]["text"], "Call");
    assert_eq!(utc_day("Sun, 23 Aug 2026 23:30:00 -0200"), "2026-08-24");
    Ok(())
}

/// Refuses every wrongly typed event field without a partial result.
#[test]
fn wrongly_typed_event_fields_are_refused() -> Result<(), Box<dyn std::error::Error>> {
    let event = |fields: Value| {
        let mut event = json!({"start_at":NOW});
        for (key, value) in fields.as_object().into_iter().flatten() {
            event[key] = value.clone();
        }
        json!([event])
    };
    let rule = |fields: Value| {
        let mut rule = json!({"freq":"weekly"});
        for (key, value) in fields.as_object().into_iter().flatten() {
            rule[key] = value.clone();
        }
        event(json!({"recurrence":rule}))
    };
    for events in [
        json!("not a list"),
        json!([5]),
        event(json!({"end_at":5})),
        event(json!({"end_at":"not a date"})),
        event(json!({"title":5})),
        event(json!({"recurrence":5})),
        event(json!({"recurrence":{}})),
        event(json!({"recurrence":{"freq":5}})),
        rule(json!({"interval":"2"})),
        rule(json!({"count":0})),
        rule(json!({"until":5})),
        rule(json!({"until":"not a date"})),
        rule(json!({"by_weekday":"mon"})),
        rule(json!({"by_weekday":[1]})),
        rule(json!({"by_weekday":["someday"]})),
        rule(json!({"by_month_day":[32]})),
        rule(json!({"exdates":[5]})),
        rule(json!({"exdates":["not a date"]})),
    ] {
        let mut item = json!({"events":events});
        assert!(
            normalize_context_schedule(item.as_object_mut().ok_or("item object")?).is_none(),
            "{item}"
        );
    }
    let mut valid = json!({"events":rule(json!({"interval":1,"by_weekday":[]}))});
    normalize_context_schedule(valid.as_object_mut().ok_or("item object")?).ok_or("valid event")?;
    assert_eq!(valid["events"][0]["recurrence"], json!({"freq":"weekly"}));
    assert_eq!(
        event_end(
            &json!({"start_at":NOW,"end_at":"2030-01-01T00:00:00Z","recurrence":{"freq":"yearly"}}),
            "9999-06-01T00:00:00.000Z"
        ),
        "2030-01-01T00:00:00Z"
    );
    Ok(())
}

/// Keeps timezone projection, elapsed duration and hand-edited event validation independent.
#[test]
fn recurring_calendar_labels_and_validation() -> Result<(), Box<dyn std::error::Error>> {
    for (zone, at, date) in [
        ("America/New_York", "2026-11-01T04:30:00.000Z", "2026-11-01"),
        ("America/New_York", "2026-11-02T04:30:00.000Z", "2026-11-01"),
        ("US/Eastern", "2027-03-14T04:30:00.000Z", "2027-03-13"),
        ("US/Eastern", "2027-03-15T04:30:00.000Z", "2027-03-15"),
        ("Asia/Kolkata", "2026-08-22T18:45:00.000Z", "2026-08-23"),
        ("-03:30", "2026-08-23T02:00:00.000Z", "2026-08-22"),
        ("+0530", "2026-08-22T18:45:00.000Z", "2026-08-23"),
        ("+05", "2026-08-22T19:00:00.000Z", "2026-08-23"),
        ("-03:3", "2026-08-23T02:00:00.000Z", "2026-08-23"),
        ("cst", "2026-08-24T00:15:00.000Z", "2026-08-23"),
        ("SystemV/EST5", "2026-08-23T02:00:00.000Z", "2026-08-22"),
        ("−03:30", "2026-08-23T02:00:00.000Z", "2026-08-22"),
        ("Mars/Olympus", "2026-08-22T18:45:00.000Z", "2026-08-22"),
    ] {
        assert_eq!(event_day(&json!({"timezone":zone}), at), date);
    }
    assert_eq!(
        event_day(
            &json!({"all_day":true,"timezone":"America/New_York"}),
            "2026-08-23T00:15:00.000Z"
        ),
        "2026-08-23"
    );
    assert_eq!(event_day(&json!({}), "invalid"), "");
    assert_eq!(
        event_end(
            &json!({"start_at":"2026-10-31T04:30:00Z","end_at":"2026-10-31T06:00:00Z","recurrence":{"freq":"daily"}}),
            "2026-11-02T04:30:00.000Z"
        ),
        "2026-11-02T06:00:00.000Z"
    );
    assert_eq!(
        event_end(
            &json!({"start_at":"2026-08-24T18:45:00.000Z","end_at":"2026-08-25T00:15:00.000+05:30","recurrence":{"freq":"daily"}}),
            "2026-08-25T18:45:00.000Z"
        ),
        "2026-08-25T00:15:00.000+05:30"
    );
    let mut normalized = json!([{
        "start_at":"2026-08-23","title":" Fixture ","timezone":" Mars/Olympus ",
        "recurrence":{"freq":" MONTHLY ","interval":1,"until":"2027-01-01","by_month_day":[30,30],
        "by_weekday":[" SUN ","sun"],"exdates":[]}
    }]);
    assert!(normalize_context_events(&mut normalized).is_some());
    assert_eq!(
        normalized,
        json!([{
            "start_at":"2026-08-23","title":"Fixture","timezone":"Mars/Olympus",
            "recurrence":{"freq":"monthly","until":"2027-01-01","by_month_day":[30],"by_weekday":["sun"]}
        }])
    );
    let mut same_at = json!([
        {"start_at":NOW,"end_at":"2026-08-22T12:00:00.000Z","title":"Same"},
        {"start_at":NOW,"end_at":"2026-08-22T11:00:00.000Z","title":"Same","recurrence":{"freq":"monthly"}},
        {"start_at":NOW,"end_at":"2026-08-22T11:00:00.000Z","title":"Same","recurrence":{
            "freq":"daily","exdates":["2026-08-24T10:00:00.000Z","2026-08-24T10:00:00.000Z"]
        }}
    ]);
    assert!(normalize_context_events(&mut same_at).is_some());
    assert_eq!(same_at[0]["end_at"], "2026-08-22T11:00:00.000Z");
    assert_eq!(same_at[0]["recurrence"]["freq"], "daily");
    assert_eq!(
        same_at[0]["recurrence"]["exdates"],
        json!(["2026-08-24T10:00:00.000Z"])
    );
    for malformed in [
        json!({"start_at":"invalid"}),
        json!({"start_at":NOW,"end_at":"invalid"}),
        json!({"start_at":NOW,"end_at":NOW}),
        json!({"start_at":NOW,"timezone":" "}),
        json!({"start_at":NOW,"all_day":"yes"}),
        json!({"start_at":NOW,"recurrence":{"freq":"unknown"}}),
        json!({"start_at":NOW,"recurrence":{"freq":"daily","count":0}}),
        json!({"start_at":NOW,"recurrence":{"freq":"daily","until":"2026-08-22"}}),
        json!({"start_at":"2026-08-23T00:15:00.000+05:30","recurrence":{"freq":"daily","until":"2026-08-22T18:45:00.000Z"}}),
        json!({"start_at":"2026-08-23X10:00:00Z"}),
        json!({"start_at":NOW,"recurrence":{"freq":"daily","by_weekday":["bad"]}}),
        json!({"start_at":NOW,"recurrence":{"freq":"monthly","by_month_day":[32]}}),
        json!({"start_at":NOW,"recurrence":{"freq":"monthly","exdates":["invalid"]}}),
    ] {
        assert!(normalize_context_events(&mut json!([malformed])).is_none());
    }
    let (_root, workspace, _) = workspace()?;
    let mut edited = item("sample-bad-event", "open");
    edited["events"] = json!([{"start_at":NOW,"recurrence":{"freq":"unknown"}}]);
    fs::write(
        workspace.pm_root().join("tasks/sample-bad-event.toon"),
        toon_format::encode_default(&edited)?,
    )?;
    let result = workspace.context_with_global(&ContextOptions::default(), NOW, None)?;
    assert_eq!(
        result["warnings"],
        json!(["item_list_item_read_failed:tasks/sample-bad-event.toon"])
    );
    Ok(())
}

/// Usage reads retain only a bounded tail and drop a clipped first line.
#[test]
fn usage_ledger_byte_boundary() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("ledger.jsonl");
    assert_eq!(usage_text(&path), "");
    fs::write(&path, "unclipped\n")?;
    assert_eq!(usage_text(&path), "unclipped\n");
    fs::write(&path, "x".repeat(262_145))?;
    assert_eq!(usage_text(&path), "");
    fs::write(&path, format!("{}\ntail\n", "x".repeat(262_145)))?;
    assert_eq!(usage_text(&path), "tail\n");
    Ok(())
}

/// Malformed semantic records cannot grant required identities; only confirmed deliveries count.
#[test]
#[allow(clippy::too_many_lines)]
fn untrusted_affinity_evidence() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    let identity = crate::AuthorIdentity::resolve(None, Some("fixture"), &BTreeMap::new());
    let runtime = workspace.pm_root().join("runtime");
    fs::create_dir_all(&runtime)?;
    let key = format!(
        "author-{}",
        &crate::history::sha256_digest(b"fixture")[..24]
    );
    let valid = json!({"role":"planner","confidence":"medium","topic":"fixture","rule_version":"v2","active_item_ids":["sample-a"],"evidence":["lineage:sample-a"]});
    for (field, value) in [
        ("role", json!("observer")),
        ("confidence", json!("low")),
        ("topic", json!("")),
        ("rule_version", json!("v1")),
        ("active_item_ids", Value::Null),
        ("active_item_ids", json!([""])),
        ("active_item_ids", json!([42])),
        ("active_item_ids", json!(["a".repeat(129)])),
        ("active_item_ids", json!(vec!["a"; 65])),
        ("evidence", Value::Null),
        ("evidence", json!([42])),
        ("evidence", json!(["a".repeat(129)])),
        ("evidence", json!(vec!["a"; 33])),
    ] {
        let mut row = valid.clone();
        row[field] = value;
        fs::write(
            runtime.join("session.json"),
            serde_json::to_vec(&json!({"semantic_attribution":{&key:row}}))?,
        )?;
        assert!(
            affinity(&workspace, &identity, NOW).claims.is_empty(),
            "{field}"
        );
    }
    fs::write(
        runtime.join("session.json"),
        serde_json::to_vec(&json!({"semantic_attribution":{&key:valid}}))?,
    )?;
    assert_eq!(
        affinity(&workspace, &identity, NOW).claims.get("sample-a"),
        Some(&1.0)
    );
    let events = [
        json!({"kind":"serve","schema_version":1,"serve_id":"legacy","author":"fixture","at":NOW}),
        json!({"kind":"serve","schema_version":2,"serve_id":"","author":"fixture","at":NOW}),
        json!({"kind":"delivery","schema_version":1,"serve_id":"legacy","author":"fixture","at":NOW}),
        json!({"kind":"serve","schema_version":2,"serve_id":"delivery","author":"fixture","at":NOW,"rows":[{"id":"not-confirmed"},{"id":"untouched"},{"id":"late"},{"id":"before"},{"id":"confirmed"}]}),
        json!({"kind":"delivery","schema_version":2,"serve_id":"delivery","author":"fixture","at":NOW,"delivered_item_ids":["untouched","late","before","confirmed"]}),
        json!({"kind":"touch","author":"fixture","item_id":"late","at":"2026-08-24T10:00:00.000Z"}),
        json!({"kind":"touch","author":"fixture","item_id":"before","at":"2026-08-21T10:00:00.000Z"}),
        json!({"kind":"touch","author":"fixture","item_id":"confirmed","at":"invalid"}),
        json!({"kind":"touch","author":"fixture","item_id":"confirmed","at":NOW}),
        json!({"kind":"touch","author":"other","item_id":"untouched","at":NOW}),
        json!({"kind":"touch","author":"fixture","item_id":"old","at":"2026-01-01T00:00:00.000Z"}),
    ];
    let mut ledger = String::from("not JSON\n");
    for event in events {
        use std::fmt::Write;
        writeln!(ledger, "{event}")?;
    }
    fs::write(runtime.join("context-usage.jsonl"), ledger)?;
    let evidence = affinity(&workspace, &identity, NOW);
    assert_eq!(evidence.usage.len(), 1, "{:?}", evidence.usage);
    assert_eq!(evidence.usage.get("confirmed"), Some(&1.0));
    Ok(())
}

/// A valid cache can only block native context when its signals could change scores.
#[test]
fn context_snapshot_cursor_boundary() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    let runtime = workspace.pm_root().join("runtime");
    fs::create_dir_all(&runtime)?;
    let mut row = item("sample-one", "open");
    row["dependencies"] =
        json!([{"id":"sample-c","kind":"related"},{"id":"sample-a","kind":"related"}]);
    fs::write(
        workspace.pm_root().join("tasks/sample-one.toon"),
        toon_format::encode_default(&row)?,
    )?;
    let path = runtime.join("context-signals-context.json");
    let scan_hash = crate::history::sha256_digest(
        format!(r#"["sample-one","{NOW}","open",null,2,null,["sample-a","sample-c"],0,0,0,0]"#)
            .as_bytes(),
    );
    let scan_cursor = format!("scan:{scan_hash}");
    for (id, source, cursor, recency, refuses) in [
        ("sample-one", "derived_index", "one", 1, false),
        ("sample-one", "derived_index", "one", 0, true),
        ("sample-stale", "derived_index", "one", 0, false),
        ("sample-one", "scan_fallback", "scan:old", 0, false),
        ("sample-one", "scan_fallback", &scan_cursor, 0, true),
    ] {
        let (origin, stored_coordinate, coordinate) = if id == "sample-stale" {
            ("release_cohort", "2026-08-21", "2026-08-21T00:00:00.000Z")
        } else {
            ("created_at", NOW, NOW)
        };
        let hash = crate::history::sha256_digest(
            format!(r#"["{id}","{origin}","{coordinate}",null,null]"#).as_bytes(),
        );
        let snapshot = json!({"format_version":3,"signal_set_version":3,"source":source,
        "source_cursor":cursor,"generated_at":NOW,"recency_evidence_fingerprint":format!("sha256:{hash}"),
        "items":[{"id":id,"signals":{"recency":recency},"signal_provenance":{"recency":{
            "source":origin,"coordinate":stored_coordinate
        }}}]});
        let bytes = serde_json::to_vec(&snapshot)?;
        fs::write(&path, &bytes)?;
        let result = workspace.context_with_global(&ContextOptions::default(), NOW, None);
        if refuses {
            assert!(
                matches!(result, Err(PmRustError::CommandRefusal { context, detail, .. })
                if context["code"] == "unsupported_native_context" && detail.contains("signals that differ"))
            );
        } else {
            assert!(result?.get("warnings").is_none());
        }
        assert_eq!(fs::read(&path)?, bytes);
    }
    fs::remove_file(workspace.pm_root().join("tasks/sample-one.toon"))?;
    let context = workspace.context_with_global(&ContextOptions::default(), NOW, None)?;
    assert!(context.get("warnings").is_none());
    Ok(())
}

/// A derived-index cursor can prove that a score-changing snapshot is stale.
#[test]
fn context_derived_cursor_boundary() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    let runtime = workspace.pm_root().join("runtime");
    fs::create_dir_all(&runtime)?;
    fs::write(
        workspace.pm_root().join("tasks/sample-one.toon"),
        toon_format::encode_default(&item("sample-one", "open"))?,
    )?;
    let hash = crate::history::sha256_digest(
        format!(r#"["sample-one","created_at","{NOW}",null,null]"#).as_bytes(),
    );
    let snapshot = json!({"format_version":3,"signal_set_version":3,"source":"derived_index",
    "source_cursor":"one","generated_at":NOW,"recency_evidence_fingerprint":format!("sha256:{hash}"),
    "items":[{"id":"sample-one","signals":{"recency":0},"signal_provenance":{"recency":{
        "source":"created_at","coordinate":NOW
    }}}]});
    let cache = runtime.join("context-signals-context.json");
    let cache_bytes = serde_json::to_vec(&snapshot)?;
    fs::write(&cache, &cache_bytes)?;
    let manifest = runtime.join("metadata-cache-manifest.json");
    let delta = runtime.join("metadata-cache-delta.json");
    let manifest_row = |version, cursor| {
        json!({"version":version,"source_cursor":cursor,"context_fingerprint":"schema",
            "entry_count":1,"directory_signatures":{}})
    };
    let delta_row = |version, schema, base| {
        json!({"version":version,"source_cursor":"two","base_source_cursor":base,
            "context_fingerprint":schema,"directory_signatures":{},"changes":{}})
    };
    for (manifest_row, delta_row, refuses) in [
        (Value::Null, None, true),
        // An index in another format is rebuilt, so the snapshot is not current to it.
        (manifest_row(9, "one"), None, false),
        (manifest_row(10, "one"), None, true),
        (manifest_row(10, "two"), None, false),
        (manifest_row(10, "one"), Some(Value::Null), true),
        (
            manifest_row(10, "one"),
            Some(delta_row(9, "schema", "one")),
            false,
        ),
        (
            manifest_row(10, "one"),
            Some(delta_row(10, "other", "one")),
            true,
        ),
        (
            manifest_row(10, "one"),
            Some(delta_row(10, "schema", "old")),
            true,
        ),
        (
            manifest_row(10, "one"),
            Some(delta_row(10, "schema", "one")),
            false,
        ),
    ] {
        fs::write(&manifest, serde_json::to_vec(&manifest_row)?)?;
        if let Some(delta_row) = delta_row {
            fs::write(&delta, serde_json::to_vec(&delta_row)?)?;
        }
        let context = workspace.context_with_global(&ContextOptions::default(), NOW, None);
        if refuses {
            assert!(
                matches!(context, Err(PmRustError::CommandRefusal { context, .. })
                if context["code"] == "unsupported_native_context")
            );
        } else {
            assert!(context?.get("warnings").is_none());
        }
        if delta.is_file() {
            fs::remove_file(&delta)?;
        }
        assert_eq!(fs::read(&cache)?, cache_bytes);
    }
    fs::create_dir(&delta)?;
    assert!(matches!(
        workspace.context_with_global(&ContextOptions::default(), NOW, None),
        Err(PmRustError::CommandRefusal { context, .. }) if context["code"] == "unsupported_native_context"
    ));
    Ok(())
}

/// Agenda ties preserve distinct reminder text and all-day focus references.
#[test]
fn agenda_same_instant_and_all_day() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, _workspace, lifecycle) = workspace()?;
    let mut row = item("sample-one", "open");
    row["deadline"] = json!(NOW);
    row["reminders"] = json!([{"at":NOW,"text":"Zulu"},{"at":NOW,"text":"Alpha"},{"at":"2026-08-20T10:00:00.000Z","text":"Past"}]);
    row["events"] =
        json!([{"start_at":NOW,"all_day":true},{"start_at":NOW,"title":"Zulu","all_day":true}]);
    for focus in [BTreeSet::new(), BTreeSet::from(["sample-one".to_owned()])] {
        let (counts, rows) = agenda(&[row.clone()], &focus, NOW, 20, &lifecycle);
        assert_eq!(counts["events"], 5);
        assert_eq!(rows.last().ok_or("last reminder")?["reminder_text"], "Zulu");
        assert!(
            rows.iter()
                .filter(|row| row["kind"] == "event")
                .all(|row| row["date"] == "2026-08-22")
        );
    }
    Ok(())
}

/// Release recency falls back on invalid dates and maintenance cannot hide a substantive event.
#[test]
fn invalid_release_and_empty_activity() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    let mut row = item("sample-one", "open");
    row["release"] = json!("2026.99.99");
    assert_eq!(recency(&workspace, &row)?, NOW);
    fs::write(
        workspace.pm_root().join("history/sample-one.jsonl"),
        format!(
            "{}\n{}\n",
            json!({"op":"history_salvage","ts":NOW}),
            json!({"op":"create","event_class":"substantive","ts":""})
        ),
    )?;
    assert_eq!(recency(&workspace, &row)?, NOW);
    Ok(())
}

/// Custom blocked roles and bounded static extension diagnostics remain visible in brief output.
#[test]
fn configured_roles_and_extension_cap() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    assert!(fixture_extension_health(&workspace, &json!({}), None)?.is_none());
    fs::write(
        workspace.pm_root().join("settings.json"),
        r#"{"schema":{"statuses":[{"id":"waiting","roles":["blocked"]}],"workflow":{"in_progress_status":"in_progress"}}}"#,
    )?;
    let lifecycle = Lifecycle::load(workspace.pm_root())?;
    assert_eq!(status_rank(&item("sample-one", "waiting"), &lifecycle), 5);
    for i in 0..21 {
        let path = workspace.pm_root().join(format!("extensions/fixture-{i}"));
        fs::create_dir_all(&path)?;
        if i % 3 == 0 {
            fs::write(
                path.join("manifest.json"),
                r#"{"name":"fixture","version":42,"entry":"absent"}"#,
            )?;
        }
        if i % 3 == 1 {
            fs::write(
                path.join("manifest.json"),
                r#"{"name":"fixture","version":"1","entry":42}"#,
            )?;
        }
    }
    let health = fixture_extension_health(&workspace, &json!({}), None)?.ok_or("extensions")?;
    assert_eq!(health["truncated"], true);
    assert_eq!(health["packages"].as_array().map(Vec::len), Some(20));
    assert!(
        workspace
            .context_with_global(
                &ContextOptions {
                    no_extension_health: true,
                    ..Default::default()
                },
                NOW,
                None
            )?
            .get("extension_health")
            .is_none()
    );
    Ok(())
}

/// Large workspaces refuse the deferred memory projection without creating derived state.
#[test]
fn context_large_workspace_boundary() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    for i in 0..10_000 {
        let row = item(&format!("sample-{i}"), "closed");
        fs::write(
            workspace.pm_root().join(format!("tasks/sample-{i}.toon")),
            toon_format::encode_default(&row)?,
        )?;
    }
    let result = workspace.context_with_global(
        &ContextOptions {
            no_extension_health: true,
            ..Default::default()
        },
        NOW,
        None,
    );
    assert!(
        matches!(result, Err(PmRustError::CommandRefusal { context, detail, .. })
        if context["code"] == "unsupported_native_context" && detail.contains("10000 items"))
    );
    assert!(!workspace.pm_root().join("runtime").exists());
    Ok(())
}

/// Tags with different parent values remain local, and an agenda-only workspace needs no empty-state suggestion.
#[test]
fn distinct_tags_and_agenda_only() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    let mut parent = item("sample-parent", "open");
    parent["type"] = json!("Feature");
    parent["tags"] = json!(["parent"]);
    let mut child = item("sample-child", "open");
    child["parent"] = json!("sample-parent");
    child["tags"] = json!(["child"]);
    for row in [&parent, &child] {
        fs::write(
            workspace
                .pm_root()
                .join(format!("tasks/{}.toon", text(row, "id"))),
            toon_format::encode_default(row)?,
        )?;
    }
    let result = workspace.context_with_global(
        &ContextOptions {
            no_extension_health: true,
            ..Default::default()
        },
        NOW,
        None,
    )?;
    assert_eq!(result["low_level"][0]["tags"], json!(["child"]));
    let limited = workspace.context_with_global(
        &ContextOptions {
            no_tags: true,
            no_extension_health: true,
            limit: Some("1".to_owned()),
            depth: Some("brief".to_owned()),
            token_budget: Some("1600".to_owned()),
            ..Default::default()
        },
        NOW,
        None,
    )?;
    assert!(limited["low_level"][0].get("tags").is_none());
    assert!(limited["next_cursor"].is_string());
    fs::remove_file(workspace.pm_root().join("tasks/sample-parent.toon"))?;
    child["status"] = json!("draft");
    child["deadline"] = json!("2026-08-23T10:00:00.000Z");
    fs::write(
        workspace.pm_root().join("tasks/sample-child.toon"),
        toon_format::encode_default(&child)?,
    )?;
    let result = workspace.context_with_global(
        &ContextOptions {
            no_extension_health: true,
            ..Default::default()
        },
        NOW,
        None,
    )?;
    assert_eq!(result["agenda"]["summary"]["events"], 1);
    assert!(result.get("suggestions").is_none());
    child["events"] = json!([{"start_at":NOW,"timezone":"Europe/Paris"}]);
    fs::write(
        workspace.pm_root().join("tasks/sample-child.toon"),
        toon_format::encode_default(&child)?,
    )?;
    assert!(
        workspace
            .context_with_global(&ContextOptions::default(), NOW, None)
            .is_ok()
    );
    Ok(())
}

/// Context propagates real storage, lifecycle and activity failures before rendering partial state.
#[test]
fn context_storage_failure_propagation() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    fs::write(workspace.pm_root().join("settings.json"), "invalid")?;
    assert!(
        workspace
            .context_with_global(&ContextOptions::default(), NOW, None)
            .is_err()
    );
    fs::write(workspace.pm_root().join("settings.json"), "{}")?;
    fs::write(
        workspace.pm_root().join("tasks/invalid.toon"),
        "invalid item",
    )?;
    let partial = workspace.context_with_global(&ContextOptions::default(), NOW, None)?;
    assert_eq!(
        partial["warnings"],
        json!(["item_list_item_read_failed:tasks/invalid.toon"])
    );
    fs::remove_file(workspace.pm_root().join("tasks/invalid.toon"))?;
    fs::create_dir_all(workspace.pm_root().join("schema/statuses.json"))?;
    assert!(
        workspace
            .context_with_global(&ContextOptions::default(), NOW, None)
            .is_err()
    );
    fs::remove_dir(workspace.pm_root().join("schema/statuses.json"))?;
    fs::write(
        workspace.pm_root().join("tasks/sample-one.toon"),
        toon_format::encode_default(&item("sample-one", "open"))?,
    )?;
    fs::write(
        workspace.pm_root().join("history/sample-one.jsonl"),
        "{broken}",
    )?;
    assert!(
        workspace
            .context_with_global(&ContextOptions::default(), NOW, None)
            .is_err()
    );
    fs::remove_file(workspace.pm_root().join("history/sample-one.jsonl"))?;
    fs::create_dir_all(workspace.pm_root().join("runtime"))?;
    fs::write(
        workspace
            .pm_root()
            .join("runtime/context-signals-context.json"),
        r#"{"format_version":3,"signal_set_version":1,"items":[]}"#,
    )?;
    let rebuilt = workspace.context_with_global(&ContextOptions::default(), NOW, None)?;
    assert_eq!(rebuilt["warnings"], json!(["context_signal_store_invalid"]));
    Ok(())
}

/// Degenerate calendar rules and incomplete recurring ends remain bounded and explicit.
#[test]
fn defensive_calendar_and_required_parent() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, _workspace, lifecycle) = workspace()?;
    let row = item("sample-one", "open");
    let mut sentinel = row.clone();
    sentinel["blocked_by"] = json!("no-active-blocker");
    assert!(blockers(&sentinel, std::slice::from_ref(&row), &lifecycle).is_empty());
    let mut other = row.clone();
    other["dependencies"] = json!([{"kind":"blocks","id":"unrelated"}]);
    assert!(blockers(&row, &[row.clone(), other], &lifecycle).is_empty());
    let mut child = row;
    child["parent"] = json!("sample-parent");
    assert_eq!(
        pack(
            &[(child, 1.0)],
            100,
            &BTreeSet::from(["sample-one".to_owned()])
        )
        .len(),
        1
    );
    assert_eq!(
        event_end(&json!({"start_at":NOW,"recurrence":{"freq":"weekly"}}), NOW),
        Value::Null
    );
    assert_eq!(
        event_dates(
            &json!({"start_at":NOW,"recurrence":{"freq":"weekly","interval":0}}),
            NOW
        )
        .len(),
        1000
    );
    Ok(())
}

/// Runs static health at the fixed context fixture clock.
fn fixture_extension_health(
    workspace: &Workspace,
    settings: &Value,
    global: Option<std::path::PathBuf>,
) -> Result<Option<Value>, PmRustError> {
    extension_health(
        workspace,
        settings,
        global,
        time::OffsetDateTime::parse(NOW, &time::format_description::well_known::Rfc3339)
            .unwrap_or(time::OffsetDateTime::UNIX_EPOCH),
    )
}

/// Configured policy is assessed even if neither scope has any installed copies.
#[test]
fn extension_policy_refuses_on_empty_inventory() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    for extensions in [
        json!({"enabled":["ghost"],"disabled":[]}),
        json!({"enabled":[],"disabled":["ghost"]}),
        json!({"policy":{"mode":"off","trust_mode":"audit"}}),
    ] {
        assert!(
            fixture_extension_health(&workspace, &json!({"extensions":extensions}), None).is_err()
        );
    }
    for extensions in [
        json!({"enabled":[],"disabled":[]}),
        json!({"policy":{"mode":"off","trust_mode":"off"}}),
    ] {
        assert!(
            fixture_extension_health(&workspace, &json!({"extensions":extensions}), None)?
                .is_none()
        );
    }
    Ok(())
}

/// Rich extension metadata and configured policy require the explicit omission flag.
#[test]
fn extension_health_refusal_boundary() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    let path = workspace.pm_root().join("extensions/fixture");
    fs::create_dir_all(&path)?;
    let basic = json!({"name":" fixture ","version":"1.0.0","entry":"entry.js","description":"Static fixture","author":"fixture"});
    fs::write(path.join("entry.js"), "export {};")?;
    fs::write(path.join("manifest.json"), serde_json::to_vec(&basic)?)?;
    let empty = json!({"extensions":{"enabled":[],"disabled":[]}});
    assert_eq!(
        fixture_extension_health(&workspace, &empty, None)?.ok_or("health")?["packages"][0]["name"],
        "fixture"
    );
    for extensions in [
        json!({"enabled":["fixture"]}),
        json!({"disabled":["fixture"]}),
        json!({"policy":{}}),
    ] {
        assert!(
            fixture_extension_health(&workspace, &json!({"extensions":extensions}), None).is_err()
        );
    }
    let mut rich = basic.clone();
    rich["contributions"] = json!({});
    fs::write(path.join("manifest.json"), serde_json::to_vec(&rich)?)?;
    assert!(fixture_extension_health(&workspace, &empty, None).is_err());
    let mut invalid = basic;
    invalid["name"] = json!(" ");
    fs::write(path.join("manifest.json"), serde_json::to_vec(&invalid)?)?;
    assert_eq!(
        fixture_extension_health(&workspace, &empty, None)?.ok_or("health")?["packages"][0]["status"],
        "degraded"
    );
    fs::write(
        path.join("manifest.json"),
        r#"{"contributions":{"service_overrides":["other","context_relevance"]}}"#,
    )?;
    assert!(
        workspace
            .context_with_global(
                &ContextOptions {
                    no_extension_health: true,
                    ..Default::default()
                },
                NOW,
                None
            )
            .is_err()
    );
    fs::write(path.join("manifest.json"), "{broken}")?;
    assert!(fixture_extension_health(&workspace, &empty, None).is_err());
    assert!(context_extension_boundary(&workspace, None).is_err());
    Ok(())
}

/// Active blocked rows cannot be repacked across bounded focus page boundaries.
#[test]
fn blocked_focus_stays_inside_its_cursor_page() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, workspace, _) = workspace()?;
    for (id, blocked) in [
        ("sample-one", false),
        ("sample-two", true),
        ("sample-three", false),
    ] {
        let mut row = item(id, "open");
        if !blocked {
            row["type"] = json!("Feature");
        }
        if blocked {
            row["blocked_by"] = json!("sample-missing");
        }
        fs::write(
            workspace.pm_root().join(format!("tasks/{id}.toon")),
            toon_format::encode_default(&row)?,
        )?;
    }
    let mut after = None;
    let mut seen = BTreeSet::new();
    for _ in 0..3 {
        let page = workspace.context_with_global(
            &ContextOptions {
                limit: Some("1".to_owned()),
                after: after.clone(),
                no_extension_health: true,
                ..Default::default()
            },
            NOW,
            None,
        )?;
        let rows = page["high_level"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(page["low_level"].as_array().into_iter().flatten())
            .collect::<Vec<_>>();
        assert_eq!(
            rows.len(),
            1,
            "each page must contain exactly one active focus item"
        );
        assert!(
            seen.insert(text(rows[0], "id").to_owned()),
            "focus item repeated across cursor pages"
        );
        after = page["next_cursor"].as_str().map(str::to_owned);
    }
    assert_eq!(seen.len(), 3);
    assert!(after.is_none());
    Ok(())
}
/// Legacy dependency aliases retain resolved fallback evidence and ignore absent-target markers.
#[test]
fn legacy_blocker_aliases_keep_the_resolved_target() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, _workspace, lifecycle) = workspace()?;
    let target = item("sample-target", "closed");
    let mut inverse = item("sample-inverse", "open");
    inverse["dependencies"] = json!([{"id":" SAMPLE-ROOT ","kind":" BLOCKS "}]);
    for kind in ["depends_on", " DEPENDS-ON ", "blocked_by"] {
        let mut root = item("sample-root", "blocked");
        root["dependencies"] = json!([
            {"id":"sample-target","kind":kind},
            {"id":"no-active-blocker","kind":"blocked_by"},
            {"id":" ","kind":"blocked_by"}
        ]);
        let corpus = vec![root.clone(), target.clone(), inverse.clone()];
        assert_eq!(blockers(&root, &corpus, &lifecycle), vec!["sample-inverse"]);
        assert_eq!(
            blocker_ids(&root, &corpus, &lifecycle, true),
            vec!["sample-inverse", "sample-target"]
        );
    }
    Ok(())
}

/// Populate independent activity and custom-lifecycle evidence for fallback tests.
fn stored_settings_lifecycle_fixture(
    workspace: &Workspace,
) -> Result<(), Box<dyn std::error::Error>> {
    fs::write(
        workspace.pm_root().join("tasks/sample-activity.toon"),
        toon_format::encode_default(&item("sample-activity", "open"))?,
    )?;
    // A custom lifecycle schema classifies "queued" as active and in progress;
    // the settings fallback must discard it together with the invalid context.
    fs::write(
        workspace.pm_root().join("tasks/sample-queued.toon"),
        toon_format::encode_default(&item("sample-queued", "queued"))?,
    )?;
    fs::create_dir_all(workspace.pm_root().join("schema"))?;
    fs::write(
        workspace.pm_root().join("schema/workflows.json"),
        r#"{"workflow":{"in_progress_status":"waiting","close_status":"done","open_status":"todo"}}"#,
    )?;
    let history = (0..12).fold(String::new(), |mut output, i| {
        let _ = writeln!(output, "{}", json!({"ts":format!("2026-08-21T10:00:{i:02}.000Z"),"op":"update","author":"fixture","patch":[]}));
        output
    });
    fs::write(
        workspace.pm_root().join("history/sample-activity.jsonl"),
        history,
    )?;
    Ok(())
}

/// Stored validation precedes every SDK override, preserves old data and never writes settings.
#[test]
fn context_stored_settings_fallback_precedes_overrides() -> Result<(), Box<dyn std::error::Error>> {
    let (root, workspace, _) = workspace()?;
    assert!(!root.path().join(".git").exists());
    stored_settings_lifecycle_fixture(&workspace)?;
    let invalid = [
        json!({"activity_limit":0}),
        json!({"activity_limit":-1}),
        json!({"activity_limit":1.5}),
        json!({"activity_limit":"2"}),
        json!({"activity_limit":null}),
        json!({"activity_limit":true}),
        json!({"activity_limit":9_007_199_254_740_992u64}),
        json!({"stale_threshold_days":0}),
        json!({"stale_threshold_days":-1}),
        json!({"stale_threshold_days":null}),
        json!({"default_depth":null}),
        json!({"next_ranking_policy":"unknown"}),
        json!({"next_ranking_policy":null}),
        json!({"sections":null}),
        json!({"sections":[]}),
        json!({"sections":{"activity":0}}),
    ];
    let valid = [
        json!({}),
        json!({"activity_limit":1}),
        json!({"activity_limit":1.0}),
        json!({"activity_limit":9_007_199_254_740_991u64}),
        json!({"default_depth":"deep"}),
        json!({"default_depth":"full"}),
        json!({"next_ranking_policy":"weighted"}),
        json!({"next_ranking_policy":"priority_floor"}),
        json!({"stale_threshold_days":7}),
        json!({"sections":{"activity":false,"future_field":null}}),
        json!({"future_field":null}),
    ];
    for (contexts, fallback) in [(&invalid[..], true), (&valid[..], false)] {
        for context in contexts {
            let settings = json!({
                "id_prefix":"sample-",
                "item_format":"toon",
                "schema":{"statuses":[{"id":"queued","aliases":["waiting"],"roles":["active"]}],"workflow":{"in_progress_status":"waiting","close_status":"done","open_status":"todo"}},
                "context":context
            });
            let before = settings.to_string();
            fs::write(workspace.pm_root().join("settings.json"), &before)?;
            for toon in [false, true] {
                for override_limit in [None, Some("0"), Some("1")] {
                    let result = workspace.context_with_global(
                        &ContextOptions {
                            sections: vec!["activity".to_owned()],
                            activity_limit: override_limit.map(str::to_owned),
                            toon,
                            ..Default::default()
                        },
                        NOW,
                        None,
                    )?;
                    let expected = override_limit
                        .and_then(|raw| raw.parse::<usize>().ok())
                        .unwrap_or_else(|| {
                            if fallback {
                                10
                            } else {
                                context["activity_limit"]
                                    .as_f64()
                                    .map_or(10, |n| if n < 2.0 { 1 } else { 12 })
                                    .min(12)
                            }
                        });
                    // proof-behavior
                    assert_eq!(
                        result["activity"].as_array().map(Vec::len),
                        Some(expected),
                        "{context}, {override_limit:?}"
                    );
                    // Only a fallback that discards every non-context setting
                    // restores the default lifecycle: with the custom schema the
                    // queued item is in progress, after fallback it is unknown.
                    // proof-behavior
                    assert_eq!(
                        result["summary"]["in_progress"],
                        json!(i32::from(!fallback)),
                        "review154: invalid stored settings must drop schema: {context}, {override_limit:?}"
                    );
                    // proof-behavior
                    assert_eq!(result.settings_warning().is_some(), fallback);
                    // proof-behavior
                    assert_eq!(
                        fs::read_to_string(workspace.pm_root().join("settings.json"))?,
                        before
                    );
                    // proof-behavior
                    assert!(result.get("settings_warning").is_none());
                }
            }
        }
    }
    Ok(())
}

/// Warning metadata survives every post-settings refusal while preserving its typed cause.
#[test]
fn context_settings_warning_survives_refusals() -> Result<(), Box<dyn std::error::Error>> {
    let (root, workspace, _) = workspace()?;
    assert!(!root.path().join(".git").exists());
    let controls = [
        ContextOptions {
            activity_limit: Some("-1".into()),
            ..Default::default()
        },
        ContextOptions {
            activity_limit: Some("bad".into()),
            ..Default::default()
        },
        ContextOptions {
            depth: Some("bad".into()),
            ..Default::default()
        },
        ContextOptions {
            sections: vec!["bad".into()],
            ..Default::default()
        },
        ContextOptions {
            token_budget: Some("bad".into()),
            ..Default::default()
        },
        ContextOptions {
            limit: Some("bad".into()),
            ..Default::default()
        },
        ContextOptions {
            intent: Some("bad".into()),
            ..Default::default()
        },
    ];
    for fallback in [false, true] {
        let settings = json!({"context":{"activity_limit":i32::from(!fallback)}}).to_string();
        fs::write(workspace.pm_root().join("settings.json"), &settings)?;
        for options in &controls {
            for toon in [false, true] {
                let options = ContextOptions {
                    toon,
                    ..options.clone()
                };
                let error = workspace
                    .context_with_global(&options, NOW, None)
                    .err()
                    .ok_or("invalid control must refuse")?;
                // proof-behavior
                assert!(
                    matches!(error, PmRustError::CommandRefusal { .. }),
                    "review154: SDK refusal classification must remain CommandRefusal"
                );
                // proof-behavior
                assert_eq!(error.settings_warning().is_some(), fallback);
                let cause = &error;
                // proof-behavior
                assert!(
                    matches!(cause, PmRustError::CommandRefusal { .. }),
                    "{cause:?}"
                );
                // proof-behavior
                assert_eq!(error.to_string(), cause.to_string());
                // proof-behavior
                assert_eq!(
                    fs::read_to_string(workspace.pm_root().join("settings.json"))?,
                    settings
                );
            }
        }
    }
    Ok(())
}

/// A valid large recurrence interval stops at the calendar domain without losing the first event.
#[test]
fn round5_recurrence_calendar_domain_boundary() {
    let start = "2026-08-22T10:00:00.000Z";
    let event =
        serde_json::json!({"start_at":start,"recurrence":{"freq":"weekly","interval":1_000_000}});
    assert_eq!(super::event_dates(&event, start), vec![start.to_owned()]);
    let event =
        serde_json::json!({"start_at":start,"recurrence":{"freq":"weekly","interval":1,"count":2}});
    assert_eq!(
        super::event_dates(&event, start),
        vec![start.to_owned(), "2026-08-29T10:00:00.000Z".to_owned()]
    );
}

/// Cutoff validation precedes storage reads and preserves the published runtime refusal.
#[test]
fn round5_invalid_cutoff_precedes_context_storage() -> Result<(), Box<dyn std::error::Error>> {
    let (_temp, workspace, _) = workspace()?;
    let path = workspace.pm_root().join("settings.json");
    let before = fs::read(&path)?;
    fs::remove_file(&path)?;
    let options = ContextOptions {
        no_extension_health: true,
        ..Default::default()
    };
    assert!(
        matches!(workspace.context_with_global(&options,"invalid",None),Err(PmRustError::CommandRefusal{detail,exit_code:1,context}) if detail=="Invalid time value" && context["code"]=="unknown_error")
    );
    fs::write(&path, &before)?;
    assert!(workspace.context_with_global(&options, NOW, None).is_ok());
    assert_eq!(fs::read(path)?, before);
    Ok(())
}

/// A real sidecar failure after runtime settings are captured propagates without writing context state.
#[test]
fn round18_late_context_registry_failure_is_read_only() -> Result<(), Box<dyn std::error::Error>> {
    let (_temp, workspace, _) = workspace()?;
    let root = workspace.pm_root();
    fs::create_dir(root.join("schema"))?;
    let status = root.join("schema/statuses.json");
    fs::write(&status, "{}")?;
    let settings = root.join("settings.json");
    let original_settings = fs::read(&settings)?;
    let original_status = fs::read(&status)?;
    let watched = root.to_path_buf();
    let selected = status.clone();
    let saved = status.with_extension("saved");
    let moved = saved.clone();
    crate::lifecycle_admission::tests::PATH_READ.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |path| {
            assert_eq!(path, watched);
            assert!(fs::rename(&selected, &moved).is_ok());
            assert!(fs::create_dir(&selected).is_ok());
        }));
    });
    let clear = crate::lifecycle_admission::tests::ClearPathRead;
    let result = workspace.context_with_global(
        &ContextOptions {
            no_extension_health: true,
            ..Default::default()
        },
        NOW,
        None,
    );
    drop(clear);
    fs::remove_dir(&status)?;
    fs::rename(&saved, &status)?;
    assert!(
        matches!(result,Err(PmRustError::Io{path,source}) if path==status && source.kind()!=std::io::ErrorKind::NotFound)
    );
    assert_eq!(fs::read(&settings)?, original_settings);
    assert_eq!(fs::read(&status)?, original_status);
    assert_eq!(fs::read_dir(root.join("tasks"))?.count(), 0);
    assert_eq!(fs::read_dir(root.join("history"))?.count(), 0);
    assert_eq!(fs::read_dir(root)?.count(), 4);
    assert_eq!(fs::read_dir(root.join("schema"))?.count(), 1);
    Ok(())
}

/// An unowned item with unparseable activity counts as unowned without an idle estimate.
#[test]
fn in_progress_counts_keep_ownership_without_a_valid_activity_timestamp()
-> Result<(), Box<dyn std::error::Error>> {
    let (_temp, workspace, lifecycle) = workspace()?;
    let now = time::OffsetDateTime::parse(NOW, &time::format_description::well_known::Rfc3339)?;
    fs::write(
        workspace.pm_root().join("history/sample-unknown.jsonl"),
        [
            json!({"ts":"unparseable", "op":"history_compact_baseline", "patch":[]}).to_string(),
            json!({"ts":"2026-08-01T00:00:00Z", "patch":[]}).to_string(),
        ]
        .join("\n"),
    )?;
    let items = [
        json!({"id":"sample-unknown","status":"in_progress","updated_at":"unparseable"}),
        json!({"id":"sample-idle","status":"in_progress","assignee":"alpha","updated_at":"2026-08-20T00:00:00Z"}),
    ];
    for (row, counts) in items.iter().zip([(1, 0), (0, 1)]) {
        let history = super::context_history(
            &workspace,
            std::slice::from_ref(row),
            &lifecycle,
            &json!({"mutation_guard":{"stale_in_progress_hours":24}}),
            now,
            None,
        )?;
        assert_eq!((history.unowned, history.idle), counts);
    }
    // A finished status can stand in for work in progress when a project has no other.
    let settings =
        json!({"schema":{"statuses":[{"id":"queued","roles":["default_open","terminal"]}]}});
    let finished = Lifecycle::from_values(&settings, &Value::Null, &Value::Null);
    let row = json!({"id":"sample-absent","status":"queued","updated_at":"2026-08-20T00:00:00Z"});
    let history = super::context_history(
        &workspace,
        std::slice::from_ref(&row),
        &finished,
        &json!({}),
        now,
        None,
    )?;
    assert_eq!(history.unowned, 1);
    Ok(())
}

/// Every core intent retains its own receipt in each encoding and budget outcome.
#[test]
fn review154_each_intent_retains_receipt() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    for name in ["orient", "handoff"] {
        for toon in [false, true] {
            for budget in ["256", "5000"] {
                let result = workspace.context_with_global(
                    &ContextOptions {
                        intent: Some(name.into()),
                        token_budget: Some(budget.into()),
                        toon,
                        no_extension_health: true,
                        ..Default::default()
                    },
                    NOW,
                    None,
                )?;
                if result.get("output_budget_exceeded").is_none() {
                    assert!(
                        result["context_intent"].is_object(),
                        "each intent retains its own receipt: {name}, toon={toon}, budget={budget}"
                    );
                    assert_eq!(result["context_intent"]["intent"], name);
                }
            }
        }
    }
    Ok(())
}

/// A terminal status named as the in-progress status is ignored since 2026.12.23: the
/// closed item is neither advisory nor ranked, and its history is never read.
#[test]
fn terminal_progress_is_ignored_and_never_read() -> Result<(), Box<dyn std::error::Error>> {
    let (_temp, workspace, _) = workspace()?;
    fs::write(
        workspace.pm_root().join("settings.json"),
        r#"{"schema":{"workflow":{"in_progress_status":"closed"}}}"#,
    )?;
    let lifecycle = Lifecycle::load(workspace.pm_root())?;
    let rows = [
        item("sample-terminal", "closed"),
        item("sample-other", "canceled"),
    ];
    fs::write(
        workspace.pm_root().join("history/sample-terminal.jsonl"),
        "invalid",
    )?;
    HISTORY_READS.set(0);
    let snapshot = super::context_history(
        &workspace,
        &rows,
        &lifecycle,
        &json!({}),
        time::OffsetDateTime::parse(NOW, &time::format_description::well_known::Rfc3339)?
            + time::Duration::hours(73),
        None,
    )?;
    assert!(snapshot.ranks.is_empty());
    assert_eq!((snapshot.unowned, snapshot.idle), (0, 0));
    assert_eq!(HISTORY_READS.get(), 0);
    Ok(())
}

/// Recency honors stored event classes before applying legacy path classification.
#[test]
fn recency_honors_event_classes_and_legacy_paths() {
    let row = item("sample-one", "open");
    let entries = [
        json!({"ts":"2026-08-22T12:00:00Z","op":"update","patch":[{"path":"/body"}]}),
        json!({"ts":"2026-08-23T00:00:00Z","op":"update","patch":[{"path":7}]}),
        json!({"ts":"2026-08-23T01:00:00Z","op":"update","patch":[{"path":"/body"},{}]}),
        json!({"ts":"2026-08-24T00:00:00Z","op":"tests_update","patch":[{"path":"/body"}]}),
        json!({"ts":"2026-08-25T00:00:00Z","op":"update","patch":[{"path":"/metadata/notes"}]}),
        json!({"ts":"2026-08-26T00:00:00Z","op":"update","event_class":"maintenance","patch":[{"path":"/body"}]}),
        json!({"ts":"2026-08-27T00:00:00Z","op":"release","event_class":"substantive"}),
        json!({"ts":"2026-08-28T00:00:00Z","op":"update","event_class":"substantive","patch":[{}]}),
    ];
    assert_eq!(super::recency(&entries, &row), "2026-08-28T00:00:00Z");
    assert_eq!(super::recency(&entries[..6], &row), "2026-08-22T12:00:00Z");
}

/// Every row must satisfy the index's timestamp grammar before recency is used.
#[test]
fn recency_rejects_unindexable_maintenance_timestamps() {
    let row = item("sample-one", "open");
    let recent = json!({"ts":"2026-08-28T00:00:00Z","event_class":"substantive"});
    for (timestamp, expected) in [
        ("2026-08-29", NOW),
        ("2026-08-29 00:00:00Z", NOW),
        ("2016-12-31T23:59:60Z", NOW),
        ("2026-08-29T00:00:00.0000000001Z", NOW),
        ("0000-02-29T00:00:00Z", NOW),
        ("0000-02-28T00:00:00Z", "2026-08-28T00:00:00Z"),
        (" 2026-08-29t00:00:00.001000z ", "2026-08-28T00:00:00Z"),
    ] {
        let maintenance = json!({"ts":timestamp,"event_class":"maintenance"});
        assert_eq!(
            super::recency(&[recent.clone(), maintenance], &row),
            expected,
            "{timestamp}"
        );
    }
}

/// An unparsed recency key retains its input and sorts below the epoch.
#[test]
fn invalid_recency_key_retains_its_raw_coordinate() {
    let invalid = "2026-02-29";
    let key = super::recency_key(invalid);
    assert_eq!(key, (None, invalid.to_owned()));
    assert!(key < super::recency_key("1970-01-01T00:00:00.000Z"));
}

/// Only valid calendar dates in item metadata are promoted to midnight.
#[test]
fn creation_date_fallback_validates_calendar_date() {
    let mut row = item("sample-one", "open");
    row["created_at"] = json!("2026-08-20");
    assert_eq!(super::release_recency(&row), "2026-08-20T00:00:00.000Z");
    row["created_at"] = json!(" 2026-08-20T01:00:00.001+01:00 ");
    assert_eq!(
        super::release_recency(&row),
        "2026-08-20T01:00:00.001+01:00"
    );
    for created in ["2026-02-29", "0000-02-29", "2026-08-20T00:00:00.0001Z"] {
        row["created_at"] = json!(created);
        assert_eq!(super::release_recency(&row), "1970-01-01T00:00:00.000Z");
    }
}

/// Unsupported context shapes retain the runtime refusal instead of a fallback warning.
#[test]
fn review154_unsupported_settings_warning_boundary() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    fs::write(
        workspace.pm_root().join("settings.json"),
        r#"{"context":[]}"#,
    )?;
    assert!(workspace.context_settings_warning().is_none());
    let result = workspace.context_with_global(&ContextOptions::default(), NOW, None);
    assert!(
        matches!(result, Err(PmRustError::CommandRefusal { context, .. }) if context["code"] == "unsupported_native_context")
    );
    Ok(())
}

/// Captured item warnings count against each intent before delivery.
#[test]
fn unreadable_item_warnings_respect_handoff_ceiling() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, workspace, _) = workspace()?;
    for index in 0..55 {
        let filename = format!("sample-{index:02}-{}.toon", "a".repeat(165));
        fs::write(workspace.pm_root().join("tasks").join(filename), [0xff])?;
    }
    for toon in [false, true] {
        let options = ContextOptions {
            intent: Some("handoff".to_owned()),
            no_extension_health: true,
            toon,
            ..Default::default()
        };
        let omitted = workspace.context_with_global(&options, NOW, None)?;
        assert_eq!(omitted["context_intent"]["result_omitted"], true);
        assert_eq!(omitted["context_intent"]["within_budget"], false);
        assert_eq!(omitted["context_intent"]["token_budget"], 2200);

        let generous = workspace.context_with_global(
            &ContextOptions {
                token_budget: Some("5000".to_owned()),
                ..options
            },
            NOW,
            None,
        )?;
        assert_eq!(generous["context_intent"]["result_omitted"], false);
        assert_eq!(generous["warnings"].as_array().map(Vec::len), Some(55));
        assert_eq!(
            generous["context_intent"]["estimated_tokens"],
            crate::read_output::measure(&generous, toon)
        );
    }
    Ok(())
}

/// Warning lookup leaves sidecar IO failures to the typed context execution path.
#[test]
fn review154_unreadable_context_sidecar_warning_boundary() -> Result<(), Box<dyn std::error::Error>>
{
    let (_root, workspace, _) = workspace()?;
    let sidecar = workspace.pm_root().join("schema/statuses.json");
    fs::create_dir_all(&sidecar)?;
    assert!(workspace.context_settings_warning().is_none());
    assert!(matches!(
        workspace.context_with_global(&ContextOptions::default(), NOW, None),
        Err(PmRustError::Io { path, .. }) if path == sidecar
    ));
    Ok(())
}
