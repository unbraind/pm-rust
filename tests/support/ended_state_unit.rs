//! The last active state of an item by its history, and the return to it.
use super::*;
use serde_json::json;

/// The built-in statuses of a tracker without a schema of its own.
fn lifecycle() -> Lifecycle {
    Lifecycle::from_values(
        &json!({}),
        &crate::list_registry::default_schema("statuses"),
        &crate::list_registry::default_schema("workflows"),
    )
}

/// One record that replaces the followed fields by the given rows.
fn record(op: &str, rows: &[(&str, &str, Value)]) -> Value {
    json!({"op":op,"patch":rows.iter().map(|(op, path, value)| json!({"op":op,"path":path,"value":value})).collect::<Vec<_>>()})
}

/// Builds an item with the given further metadata.
fn document(kind: &str, extra: &Value) -> Result<ItemDocument, serde_json::Error> {
    let mut item = json!({
        "id":"sample-one","title":"One","description":"","type":kind,"status":"closed",
        "priority":2,"tags":[],"created_at":"2026-08-22T10:00:00.000Z",
        "updated_at":"2026-08-22T10:00:00.000Z","body":""
    });
    for (key, value) in extra.as_object().into_iter().flatten() {
        item[key] = value.clone();
    }
    serde_json::from_value(item)
}

/// Every recorded shape of a change moves the followed fields, and nothing else does.
#[test]
fn history_shapes_lead_to_the_last_active_state() {
    let created =
        json!({"status":"open","expected_result":"Plan","actual_result":" ","plan_mode":"review"});
    let end = record("close", &[("replace", "/metadata/status", json!("closed"))]);
    let plan = Some(StateBeforeEnd {
        results: vec![("expected_result", json!("Plan"))],
        plan_mode: Some("review".to_owned()),
    });
    for created in [
        record(
            "create",
            &[("replace", "", json!({"metadata":created,"body":""}))],
        ),
        record("create", &[("add", "/metadata", created.clone())]),
        record("create", &[("add", "/front_matter", created.clone())]),
    ] {
        assert_eq!(before_end(&[created, end.clone()], &lifecycle()), plan);
    }
    let first = record("create", &[("add", "/metadata", created)]);
    let changed = record(
        "update",
        &[
            ("remove", "/metadata/expected_result", Value::Null),
            ("replace", "/front_matter/actual_result", json!("Broken")),
            ("replace", "/metadata/plan_mode", json!("unheard of")),
            ("replace", "/metadata/title", json!("Two")),
        ],
    );
    let damaged = json!({"op":"update","patch":[{"op":"remove"},{"path":"/metadata/status"}]});
    assert_eq!(
        before_end(
            &[first.clone(), changed, damaged, end.clone()],
            &lifecycle()
        ),
        Some(StateBeforeEnd {
            results: vec![("actual_result", json!("Broken"))],
            plan_mode: None,
        })
    );
    // An item created as closed and a compacted history record no active state.
    assert_eq!(before_end(std::slice::from_ref(&end), &lifecycle()), None);
    assert_eq!(before_end(&[], &lifecycle()), None);
    // A restored item goes on from its history; a create after a deletion is another item.
    let deleted = record("delete", &[("remove", "/metadata", Value::Null)]);
    let again = |op| record(op, &[("add", "/metadata", json!({"status":"closed"}))]);
    assert_eq!(
        before_end(
            &[first.clone(), deleted.clone(), again("restore")],
            &lifecycle()
        ),
        plan
    );
    assert_eq!(
        before_end(&[first.clone(), deleted, again("import")], &lifecycle()),
        None
    );
    // A status the tracker no longer has keeps the results, and a mode changed in it is unknown.
    let gone = |mode: &str| {
        record(
            "update",
            &[
                ("replace", "/metadata/status", json!("gone")),
                ("replace", "/metadata/plan_mode", json!(mode)),
            ],
        )
    };
    assert_eq!(
        before_end(&[first.clone(), gone("review"), end.clone()], &lifecycle()),
        plan
    );
    assert_eq!(
        before_end(&[first, gone("approved"), end], &lifecycle()).map(|state| state.plan_mode),
        Some(None)
    );
    assert_eq!(before_end(&[gone("approved")], &lifecycle()), None);
}

/// Cleared and restored evidence is counted and named as in the published receipt.
#[test]
fn return_names_what_it_cleared_and_restored() -> Result<(), Box<dyn std::error::Error>> {
    let mut item = document(
        "Task",
        &json!({"closed_at":"2026-08-22T10:00:00.000Z","resolution":" ","fixed_version":null,
            "expected_result":"Fixed","duplicate_of":["sample-two"]}),
    )?;
    let earlier = StateBeforeEnd {
        results: vec![
            ("expected_result", json!("Plan")),
            ("actual_result", json!("Broken")),
        ],
        plan_mode: Some("review".to_owned()),
    };
    let returned = return_to_work(&mut item, Some(earlier)).report(&item);
    assert_eq!(returned.changed, 5);
    assert_eq!(
        returned.warnings,
        [
            "terminal_evidence_cleared:sample-one:closed_at,expected_result:pm item reopen sample-one \"<reason>\" keeps the closure as recurrence evidence",
            "earlier_results_restored:sample-one:expected_result,actual_result:the item holds again what its history records before it ended",
        ]
    );
    assert_eq!(
        Value::Object(item.metadata.extra.clone()),
        json!({"duplicate_of":["sample-two"],"expected_result":"Plan","actual_result":"Broken"})
    );
    let mut bare = document("Task", &json!({}))?;
    let returned = return_to_work(&mut bare, None).report(&bare);
    assert_eq!((returned.changed, returned.warnings.len()), (0, 0));
    let mut marked = document("Task", &json!({"duplicate_of":"sample-two"}))?;
    let returned = return_to_work(&mut marked, None);
    assert_eq!(returned.report(&marked).changed, 1);
    assert!(marked.metadata.extra.is_empty());
    // A plan gets a mode in which it can be changed again.
    for (kind, stored, before, expected, changed) in [
        ("Plan", "completed", Some("review"), "review", 1),
        (" plan ", "superseded", Some("completed"), "draft", 1),
        ("Plan", "completed", None, "draft", 1),
        ("Plan", "approved", Some("review"), "approved", 0),
        ("Task", "completed", Some("review"), "completed", 0),
    ] {
        let mut item = document(kind, &json!({"plan_mode":stored}))?;
        let state = StateBeforeEnd {
            results: Vec::new(),
            plan_mode: before.map(str::to_owned),
        };
        let returned = return_to_work(&mut item, Some(state));
        assert_eq!(returned.report(&item).changed, changed);
        assert_eq!(
            item.metadata.extra["plan_mode"], expected,
            "{kind} {stored}"
        );
    }
    Ok(())
}

/// A result that the same write names is an edit of its own and not a restored one.
#[test]
fn report_follows_the_stored_item() -> Result<(), Box<dyn std::error::Error>> {
    let mut item = document(
        "Task",
        &json!({"resolution":"Done","expected_result":"Fixed","actual_result":"Same"}),
    )?;
    let earlier = StateBeforeEnd {
        results: vec![
            ("resolution", json!("Plan")),
            ("expected_result", json!("Wanted")),
            ("actual_result", json!("Same")),
        ],
        plan_mode: None,
    };
    let returned = return_to_work(&mut item, Some(earlier));
    item.metadata
        .extra
        .insert("resolution".to_owned(), json!("Given"));
    assert_eq!(
        returned.report(&item).warnings,
        [
            "terminal_evidence_cleared:sample-one:expected_result:pm item reopen sample-one \"<reason>\" keeps the closure as recurrence evidence",
            "earlier_results_restored:sample-one:expected_result:the item holds again what its history records before it ended",
        ]
    );
    Ok(())
}

/// The completion time follows a move between done and not done, and nothing else.
#[test]
fn completion_time_follows_the_status() -> Result<(), Box<dyn std::error::Error>> {
    let (now, earlier) = ("2026-08-22T11:00:00.000Z", "2026-08-22T10:00:00.000Z");
    let statuses = json!({"statuses":[
        {"id":"open","roles":["draft"]},
        {"id":"closed","roles":["terminal","terminal_done","default_close"]},
        {"id":"verified","roles":["terminal","terminal_done"]},
        {"id":"canceled","roles":["terminal","terminal_canceled"],"aliases":["dropped"]}
    ]});
    let lifecycle = Lifecycle::from_values(
        &json!({}),
        &statuses,
        &crate::list_registry::default_schema("workflows"),
    );
    for (from, to, held, expected) in [
        ("open", "closed", None, Some(now)),
        ("canceled", "verified", Some(earlier), Some(now)),
        ("closed", "verified", Some(earlier), Some(earlier)),
        ("closed", "verified", None, None),
        ("closed", "canceled", Some(earlier), None),
        ("canceled", "dropped", Some(earlier), Some(earlier)),
        ("open", "open", Some(earlier), Some(earlier)),
    ] {
        let mut item = document(
            "Task",
            &held.map_or(json!({}), |at| json!({"completed_at":at})),
        )?;
        item.metadata.status = to.to_owned();
        settle_completion(&mut item, from, &lifecycle, now);
        assert_eq!(
            item.metadata
                .extra
                .get("completed_at")
                .and_then(Value::as_str),
            expected,
            "{from} -> {to}"
        );
    }
    Ok(())
}
