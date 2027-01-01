//! Schema fields and stored texts around the duplicate mark.
use super::*;
use serde_json::json;

/// Reads the mark rules of a tracker whose fields are in the settings and in their own file.
fn rules(inline: &Value, file: Option<&str>) -> Result<(bool, bool), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    if let Some(file) = file {
        std::fs::create_dir(directory.path().join("schema"))?;
        std::fs::write(directory.path().join("schema/fields.json"), file)?;
    }
    let found = schema(directory.path(), &json!({"schema":{"fields":inline}}))?;
    Ok((found.stored_by_field, found.clearable))
}

/// Every accepted shape of a definition decides as the published field registry does.
#[test]
fn field_definitions_decide_about_the_mark() -> Result<(), Box<dyn std::error::Error>> {
    for (field, expected) in [
        (json!({"key":"duplicate_of"}), (true, true)),
        (
            json!({"key":"Duplicate-Of","allow_unset":false}),
            (true, false),
        ),
        (
            json!({"key":"twin","metadata_key":null,"front_matter_key":"duplicate of"}),
            (true, true),
        ),
        // An explicit key that names nothing must not fall back onto item metadata.
        (
            json!({"key":"duplicate_of","metadata_key":" "}),
            (false, true),
        ),
        (json!({"key":"twin","metadata_key":" "}), (false, true)),
        (
            json!({"key":"duplicate_of","metadata_key":"twin"}),
            (false, false),
        ),
        (
            json!({"key":"duplicate_of","metadata_key":"twin","commands":["list"]}),
            (false, true),
        ),
        // A command no field has leaves the default, which includes the update.
        (
            json!({"key":"twin","cli_flag":"Duplicate_Of","commands":["close", 1]}),
            (false, false),
        ),
        (
            json!({"key":"twin","cli_aliases":["--duplicate-of"]}),
            (false, false),
        ),
        (
            json!({"key":"twin","cli_aliases":"duplicate_of"}),
            (false, true),
        ),
        (json!({"key":" "}), (false, true)),
        (json!({"metadata_key":"duplicate_of"}), (false, true)),
        (json!("duplicate_of"), (false, true)),
    ] {
        assert_eq!(rules(&json!([field]), None)?, expected, "{field}");
    }
    Ok(())
}

/// The fields file adds to the settings and replaces a definition of the same key.
#[test]
fn fields_file_replaces_definitions_of_the_settings() -> Result<(), Box<dyn std::error::Error>> {
    let inline = json!([{"key":"twin","metadata_key":"duplicate_of","allow_unset":false}]);
    assert_eq!(rules(&inline, None)?, (true, false));
    for file in [
        r#"[{"key":"twin"}]"#,
        r#"{"fields":[{"key":"twin"}]}"#,
        r#"{"definitions":[{"key":"twin"}]}"#,
    ] {
        assert_eq!(rules(&inline, Some(file))?, (false, true), "{file}");
    }
    assert_eq!(rules(&inline, Some("broken"))?, (true, false));
    let directory = tempfile::tempdir()?;
    std::fs::create_dir_all(directory.path().join("schema/fields.json"))?;
    assert!(matches!(
        schema(directory.path(), &json!({})),
        Err(PmRustError::Io { .. })
    ));
    Ok(())
}

/// Only the texts pm wrote for the mark go with it.
#[test]
fn mark_takes_its_own_texts_only() -> Result<(), Box<dyn std::error::Error>> {
    let mut document: ItemDocument = serde_json::from_value(json!({
        "id":"sample-one","title":"One","description":"","type":"Task","status":"closed",
        "priority":2,"tags":[],"created_at":"2026-08-22T10:00:00.000Z",
        "updated_at":"2026-08-22T10:00:00.000Z","body":"",
        "duplicate_of":"sample-two","close_reason":"Duplicate of sample-two",
        "resolution":"Own text","expected_result":"Canonical item sample-two tracks the work."
    }))?;
    let found = drop_earlier(&mut document);
    assert_eq!(
        found.iter().map(|(key, _)| *key).collect::<Vec<_>>(),
        ["duplicate_of", "close_reason", "expected_result"]
    );
    assert_eq!(
        document.metadata.extra.keys().collect::<Vec<_>>(),
        ["resolution"]
    );
    // A schema field can store something else than a mark under the key.
    document
        .metadata
        .extra
        .insert(MARK.to_owned(), json!(["sample-two"]));
    assert!(drop_earlier(&mut document).is_empty());
    assert_eq!(document.metadata.extra[MARK], json!(["sample-two"]));
    Ok(())
}
