//! Real published delivery API parity for receipt-overhead snapshot continuations.

use crate::{ListOptions, PmRustError, published_cli};
use base64::Engine as _;
use serde_json::{Value, json};
use std::{fs, path::Path};

/// Uses identical producer snapshots at the native and published delivery boundaries.
fn source(padding: usize) -> Value {
    let mut source = super::final_receipt_boundary_source();
    for row in source["items"].as_array_mut().into_iter().flatten() {
        row["title"] = json!("x".repeat(106));
    }
    if padding > 0 {
        source["filters"]["padding"] = json!("z".repeat(padding));
    }
    source["total"] = json!(75);
    source["has_more"] = json!(true);
    source["next_cursor"] = json!(crate::pagination::encode(
        &json!({"version":1,"fingerprint":"fp","after_id":"demo-42","after_index":42}),
    ));
    source
}

/// Runs the installed SDK's actual delivery and rendering functions without replacing either.
fn published(
    package: &Path,
    directory: &Path,
    source: &Value,
) -> Result<Value, Box<dyn std::error::Error>> {
    let input = directory.join("input.json");
    fs::write(&input, serde_json::to_vec(source)?)?;
    let driver = directory.join("delivery.mjs");
    let adapter = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/oracle/private-bundle.mts");
    fs::write(
        &driver,
        format!(
            r"
import {{readFileSync}} from 'node:fs';
import {{pathToFileURL}} from 'node:url';
const {{attachReadOutputContracts}}=await import(pathToFileURL({}));
const {{oraclePrivateBundle}}=await import(pathToFileURL({}));
const {{formatBuiltInOutput}}=oraclePrivateBundle({});
const source=JSON.parse(readFileSync(process.argv[2],'utf8'));
const options={{for:'triage',outputBudget:'1000',limit:'30',outputLimit:'100',full:true,resolvedOutputFormat:'toon'}};
const first=attachReadOutputContracts('list',options,structuredClone(source));
const cursor=first.output_budget_truncation.continuations[0].cursor;
let retry;
try {{const result=attachReadOutputContracts('list',{{...options,outputCursor:cursor}},structuredClone(source));retry={{ok:true,result,wire:formatBuiltInOutput(result,'toon')}};}}
catch(error) {{retry={{ok:false,detail:error.message,context:error.context}};}}
console.log(JSON.stringify({{first,wire:formatBuiltInOutput(first,'toon'),retry}}));
",
            serde_json::to_string(&package.join("dist/cli-bundle/sdk.js"))?,
            serde_json::to_string(&adapter)?,
            serde_json::to_string(package)?
        ),
    )?;
    let mut command = published_cli::oracle_command(
        std::env::var("PM_NODE_INTERPRETER").unwrap_or_else(|_| "node".to_owned()),
    );
    crate::test_process_environment::isolate_environment(&mut command);
    let output = command
        .env("DO_NOT_TRACK", "1")
        .arg(driver)
        .arg(input)
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

/// Exercises every native assertion even when the optional published installation is absent.
fn native(source: &Value) -> Result<Value, Box<dyn std::error::Error>> {
    let options = ListOptions {
        intent: Some("triage".to_owned()),
        output_budget: Some("1000".to_owned()),
        limit: Some("30".to_owned()),
        output_limit: Some("100".to_owned()),
        full: true,
        toon: true,
        ..Default::default()
    };
    let initial = super::super::attach(source.clone(), &options, 1000);
    let initial_fingerprint = initial.row_fingerprint();
    let initial_rows = initial["items"].clone();
    let first = super::super::deliver(source.clone().into(), &options, &options, Some(1000), None)?;
    let raw = first["output_budget_truncation"]["continuations"][0]["cursor"]
        .as_str()
        .ok_or_else(|| format!("missing continuation: {}", first.value))?;
    let cursor: Value =
        serde_json::from_slice(&base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(raw)?)?;
    assert!(cursor["o"].as_u64().is_some_and(|offset| offset > 0));
    assert_eq!(cursor["f"], initial_fingerprint);
    let mut retry = options.clone();
    retry.output_cursor = Some(raw.to_owned());
    let result = super::super::deliver(source.clone().into(), &retry, &retry, Some(1000), None)?;
    assert!(crate::read_output::measure(&result, true) <= 1000);
    let offset = usize::try_from(cursor["o"].as_u64().ok_or("offset")?)?;
    assert_eq!(result["items"][0]["id"], initial_rows[offset]["id"]);
    let mut changed = source.clone();
    changed["items"][0]["title"] = json!("q".repeat(106));
    assert!(matches!(
        super::super::deliver(changed.into(), &retry, &retry, Some(1000), None),
        Err(PmRustError::ReadCursor {
            code: "read_output_cursor_stale",
            ..
        })
    ));
    let wire = crate::stringify_toon(&result)?;
    let retry = json!({"ok":true,"result":result.value,"wire":wire});
    let wire = crate::stringify_toon(&first)?;
    Ok(json!({"first":first.value,"wire":wire,"retry":retry}))
}

/// First-page and unchanged replay parity across the receipt-overhead boundary.
#[test]
fn continuation_matches_published_on_both_intent_passes() -> Result<(), Box<dyn std::error::Error>>
{
    let oracle = published_cli::published_cli_or_skip("intent delivery continuation");
    for padding in [0, 104, 136] {
        let source = source(padding);
        let actual = native(&source)?;
        if let Some(oracle) = &oracle {
            let directory = tempfile::tempdir()?;
            let expected = published(&oracle.package_root, directory.path(), &source)?;
            assert_eq!(actual["first"], expected["first"]);
            assert_eq!(actual["wire"], expected["wire"]);
            assert_eq!(actual["retry"], expected["retry"]);
        }
    }
    Ok(())
}

/// A suffix an intent compacts away still identifies the original producer row.
#[test]
fn edits_hidden_by_intent_compaction_invalidate_the_cursor()
-> Result<(), Box<dyn std::error::Error>> {
    let mut before = source(0);
    before["items"][0]["title"] = json!(format!("{}a", "z".repeat(9000)));
    let options = ListOptions {
        intent: Some("triage".to_owned()),
        output_budget: Some("1000".to_owned()),
        limit: Some("30".to_owned()),
        full: true,
        toon: true,
        ..Default::default()
    };
    let projected = super::super::attach(before.clone(), &options, 1000);
    let count = projected["items"].as_array().ok_or("intent rows")?.len();
    let fingerprint = crate::ListOutput::from(before.clone()).prefix_fingerprint(count);
    let mut after = before;
    after["items"][0]["title"] = json!(format!("{}b", "z".repeat(9000)));
    assert_eq!(
        super::super::attach(after.clone(), &options, 1000)["items"],
        projected["items"]
    );
    let mut replay = options.clone();
    replay.output_cursor = Some(crate::pagination::encode(
        &json!({"v":1,"c":"list","p":"items","o":1,"n":count,"f":fingerprint}),
    ));
    assert!(matches!(
        super::super::deliver(after.into(), &replay, &replay, Some(1000), None),
        Err(PmRustError::ReadCursor {
            code: "read_output_cursor_stale",
            ..
        })
    ));
    Ok(())
}
