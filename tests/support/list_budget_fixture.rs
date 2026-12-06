//! Shared tracker and snapshot-bound replay for the CLI and SDK list budget tests.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

/// Fixed read clock keeps the budget at its receipt boundary.
pub const CLOCK: &str = "2026-01-02T00:00:00Z";

/// Output budget, replay selection and the sole retained row, if delivery fits.
pub const CASES: [(usize, bool, Option<&str>); 5] = [
    (390, false, None),
    (595, false, None),
    (668, true, None),
    (721, false, Some("demo-0")),
    (850, true, Some("demo-1")),
];

/// Three rows leave a producer continuation when the first two are selected.
pub fn tracker() -> std::io::Result<tempfile::TempDir> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join(".agents/pm");
    let tasks = root.join("tasks");
    std::fs::create_dir_all(&tasks)?;
    std::fs::write(root.join("settings.json"), "{}")?;
    for i in 0..3 {
        let id = format!("demo-{i}");
        std::fs::write(
            tasks.join(format!("{id}.toon")),
            format!(
                r#"id: {id}
title: {}
description: ""
type: Task
status: open
priority: 2
tags: []
created_at: "{CLOCK}"
updated_at: "{CLOCK}"
body: ""
"#,
                "x".repeat(254)
            ),
        )?;
    }
    Ok(dir)
}

/// Replays the second row in the same full, uncompacted producer snapshot.
pub fn replay(original: &Value) -> Result<String, Box<dyn std::error::Error>> {
    let mut items = original["items"].clone();
    assert_eq!(items.as_array().ok_or("producer rows")?.len(), 2);
    items.sort_all_objects();
    let snapshot = format!(r#"{{"path":"items","value":{items}}}"#);
    let digest = URL_SAFE_NO_PAD.encode(Sha256::digest(snapshot.as_bytes()));
    Ok(URL_SAFE_NO_PAD.encode(serde_json::to_vec(
        &json!({"v":1,"c":"list","p":"items","o":1,"n":2,"f":&digest[..16]}),
    )?))
}
