//! Whole-document supplied-field validation, legacy compatibility and read boundaries.
use super::*;

/// Constructs a valid supplied value for each published declarative rule.
fn example(rule: &Value) -> Value {
    match rule["kind"].as_str().unwrap_or_default() {
        "string" | "normalized" => json!("fixture"),
        "boolean" => json!(true),
        "number" => json!(rule["min"].as_f64().unwrap_or(1.0)),
        "literal" => rule["allowed"][0].clone(),
        "object" => Value::Object(
            rule["fields"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(key, rule)| (key.clone(), example(rule)))
                .collect(),
        ),
        "record" => json!({"fixture":example(&rule["item"])}),
        "array" => json!([example(&rule["item"])]),
        "pair" => json!(["open", "closed"]),
        "union" => example(&rule["variants"][0]),
        _ => Value::Null,
    }
}

/// Every supplied setting is checked before a valid context override can survive.
#[test]
fn whole_settings_validation_preserves_legacy_documents() -> Result<(), Box<dyn std::error::Error>>
{
    let complete = example(&SHAPE);
    assert!(valid(&complete));
    for key in [
        "id_prefix",
        "author_default",
        "locks",
        "extensions",
        "providers",
    ] {
        let mut missing = complete.clone();
        missing
            .as_object_mut()
            .map(|fields| fields.shift_remove(key));
        assert!(!valid(&missing), "missing required {key}");
    }
    for key in complete
        .as_object()
        .into_iter()
        .flatten()
        .map(|(key, _)| key)
    {
        let mut settings = complete.clone();
        settings[key] = Value::Null;
        assert!(!valid(&settings), "{key}");
        let read = validated(settings);
        assert!(read.fallback);
        assert_eq!(read.value, json!({}));
    }
    for settings in [
        json!({}),
        json!({"id_prefix":"sample-","context":{"activity_limit":1}}),
        json!({"extension_package":{"future":null},"context":{"future":null}}),
    ] {
        assert!(valid(&settings));
        let read = validated(settings.clone());
        assert!(!read.fallback);
        assert!(!read.unsupported_context);
        assert_eq!(read.value, settings);
    }
    assert!(validated(json!({"context":null})).unsupported_context);
    for partial in [
        json!({"schema":{"statuses":[{"id":"queued","aliases":[null,"waiting"]}]}}),
        json!({"item_types":{"definitions":[{"name":"Task","aliases":[null,"work"]}]}}),
        json!({"search":{"max_results":1.9}}),
    ] {
        assert!(valid(&partial));
        let mut versioned = partial;
        versioned["version"] = json!(1);
        assert!(!valid(&versioned));
    }
    assert!(conforms(&Value::Null, &json!({"kind":"null"})));
    assert!(!conforms(&json!(false), &json!({"kind":"null"})));
    let root = tempfile::tempdir()?;
    let tracker = root.path().join(".agents/pm");
    std::fs::create_dir_all(&tracker)?;
    let path = tracker.join("settings.json");
    std::fs::write(&path, r#"{"extensions":42,"context":{"activity_limit":1}}"#)?;
    let workspace = Workspace::discover(root.path())?;
    let read = workspace.read_settings()?;
    assert_eq!(*read, json!({}));
    assert!(read.settings_warning().is_some());
    std::fs::remove_file(path)?;
    assert!(workspace.read_settings().is_err());
    Ok(())
}

/// A stored field named required must still be validated in a legacy document.
#[test]
fn legacy_schema_field_required_retains_its_boolean_rule() {
    let mut settings = json!({
        "context": {"activity_limit":1},
        "schema":{"fields":[{"key":"estimate","required":true}]},
    });
    assert!(valid(&settings));
    settings["schema"]["fields"][0]["required"] = json!("yes");
    let read = validated(settings);
    // proof-behavior
    assert!(read.fallback);
    assert_eq!(read.value, json!({}));
}

/// Scalar, collection and range boundaries use the same validator as stored reads.
#[test]
fn settings_rule_boundaries() {
    for (rule, accepted, rejected) in [
        (json!({"kind":"string"}), json!(""), json!(1)),
        (json!({"kind":"boolean"}), json!(false), Value::Null),
        (json!({"kind":"number"}), json!(-1.5), json!("1")),
        (
            json!({"kind":"number","int":true}),
            json!(9_007_199_254_740_991u64),
            json!(1.5),
        ),
        (
            json!({"kind":"number","int":true}),
            json!(1),
            json!(9_007_199_254_740_992u64),
        ),
        (json!({"kind":"number","positive":true}), json!(1), json!(0)),
        (
            json!({"kind":"number","min":0,"max":2}),
            json!(0),
            json!(-1),
        ),
        (json!({"kind":"number","min":0,"max":2}), json!(2), json!(3)),
        (
            json!({"kind":"literal","allowed":["yes"]}),
            json!("yes"),
            json!("no"),
        ),
        (
            json!({"kind":"object","fields":{"x":{"kind":"string"}}}),
            json!({}),
            json!({"x":1}),
        ),
        (
            json!({"kind":"record","item":{"kind":"string"}}),
            json!({"x":""}),
            json!({"x":false}),
        ),
        (
            json!({"kind":"array","item":{"kind":"string"}}),
            json!([""]),
            json!([false]),
        ),
        (
            json!({"kind":"array","item":{"kind":"string"},"maxLength":1}),
            json!([""]),
            json!(["", ""]),
        ),
        (json!({"kind":"pair"}), json!(["a", "b"]), json!(["a"])),
        (
            json!({"kind":"pair"}),
            json!(["a", "b"]),
            json!(["a", false]),
        ),
        (
            json!({"kind":"union","variants":[{"kind":"string"},{"kind":"boolean"}]}),
            json!(false),
            json!(1),
        ),
        (
            json!({"kind":"normalized","maxLength":8}),
            json!("Name"),
            json!(""),
        ),
        (
            json!({"kind":"normalized","maxLength":8}),
            json!("a"),
            json!("abcdefghi"),
        ),
        (
            json!({"kind":"normalized","maxLength":8}),
            json!("a"),
            json!(" a"),
        ),
        (
            json!({"kind":"normalized","maxLength":8,"token":true}),
            json!("a-1"),
            json!("a--1"),
        ),
        (
            json!({"kind":"normalized","maxLength":8,"token":true}),
            json!("a1"),
            json!("A"),
        ),
    ] {
        assert!(conforms(&accepted, &rule), "{rule}, {accepted}");
        assert!(!conforms(&rejected, &rule), "{rule}, {rejected}");
        assert!(!conforms(&Value::Null, &rule));
    }
    for rule in [
        json!({}),
        json!({"kind":"unknown"}),
        json!({"kind":"literal"}),
        json!({"kind":"object"}),
        json!({"kind":"union"}),
        json!({"kind":"normalized"}),
    ] {
        assert!(!conforms(&json!({}), &rule));
        assert!(!conforms(&json!("a"), &rule));
    }
}

#[test]
fn orientation_validation_precedes_sidecars_and_preserves_typed_refusals()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let tracker = temp.path().join(".agents/pm");
    std::fs::create_dir_all(&tracker)?;
    let path = tracker.join("settings.json");
    let settings = r#"{"extensions":42,"schema":{"files":{"statuses":"missing.json"}}}"#;
    std::fs::write(&path, settings)?;
    let read = crate::ownership::orientation_settings(&tracker)?;
    assert!(read.fallback);
    assert_eq!(read.value["schema"]["files"], Value::Null);

    let workspace = Workspace::discover(temp.path())?;
    let now = "2026-11-18T12:00:00Z";
    let options = crate::ContextOptions {
        no_extension_health: true,
        ..Default::default()
    };
    let output = workspace.context(&options, now)?;
    assert_eq!(
        output.settings_warning(),
        Some(crate::json_output::SETTINGS_FALLBACK_WARNING)
    );
    let invalid = crate::ContextOptions {
        depth: Some("invalid".to_owned()),
        ..options
    };
    let Err(error @ PmRustError::CommandRefusal { .. }) = workspace.context(&invalid, now) else {
        return Err("expected a typed usage refusal".into());
    };
    assert_eq!(error.settings_warning(), output.settings_warning());
    assert_eq!(std::fs::read_to_string(&path)?, settings);
    // A hard refusal bypasses the configured sidecar and carries no fallback warning.
    let unsupported = r#"{"context":[],"schema":{"files":{"statuses":"missing.json"}}}"#;
    std::fs::write(&path, unsupported)?;
    let result = workspace.context(&invalid, now);
    let Err(error @ PmRustError::CommandRefusal { .. }) = result else {
        return Err("expected a typed unsupported-context refusal".into());
    };
    assert!(matches!(
        &error,
        PmRustError::CommandRefusal { context, .. }
            if context["code"] == "unsupported_native_context"
    ));
    assert_eq!(error.settings_warning(), None);
    assert_eq!(std::fs::read_to_string(&path)?, unsupported);

    let error = PmRustError::Io {
        path,
        source: std::io::Error::other("read failed"),
    }
    .with_settings_fallback(true);
    assert!(matches!(error, PmRustError::Io { .. }));
    assert_eq!(error.settings_warning(), None);
    Ok(())
}

/// Late default-sidecar failures stay typed even after stored settings fall back.
#[test]
fn fallback_context_keeps_late_schema_error_typed() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let tracker = temp.path().join(".agents/pm");
    std::fs::create_dir_all(tracker.join("schema"))?;
    std::fs::create_dir(tracker.join("tasks"))?;
    let settings = r#"{"extensions":42}"#;
    std::fs::write(tracker.join("settings.json"), settings)?;
    let workspace = Workspace::discover(temp.path())?;
    let tracker = workspace.pm_root();
    let path = tracker.join("schema/statuses.json");
    std::fs::write(&path, "{}")?;
    let original = path.with_extension("before");
    let (observed, saved) = (path.clone(), original.clone());
    crate::lifecycle_admission::tests::PATH_READ.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |_| {
            assert!(std::fs::rename(&observed, &saved).is_ok());
            assert!(std::fs::create_dir(&observed).is_ok());
        }));
    });
    let clear = crate::lifecycle_admission::tests::ClearPathRead;
    let result = workspace.context_with_global(
        &crate::ContextOptions {
            no_extension_health: true,
            ..Default::default()
        },
        "2026-11-18T12:00:00Z",
        None,
    );
    drop(clear);
    assert!(matches!(result, Err(PmRustError::Io { path: rejected, .. }) if rejected == path));
    std::fs::remove_dir(&path)?;
    std::fs::rename(original, &path)?;
    assert_eq!(std::fs::read_to_string(path)?, "{}");
    assert_eq!(
        std::fs::read_to_string(tracker.join("settings.json"))?,
        settings
    );
    Ok(())
}
