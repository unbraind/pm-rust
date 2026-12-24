//! Canonical JSON output ceilings, compaction and continuation receipts.

use crate::{ListOptions, ListOutput, PmRustError, list::bound, pagination};
use serde_json::{Value, json};

/// Estimates output tokens using the published UTF-8 byte heuristic.
#[cfg(test)]
pub(crate) fn estimate(value: &(impl serde::Serialize + ?Sized), pretty: bool) -> usize {
    let bytes = if pretty {
        crate::stringify_json(value, true).len() + 1
    } else {
        crate::stringify_json(value, false).len()
    };
    bytes.div_ceil(4)
}

/// Stabilizes a self-referential receipt estimate after changing output content.
#[cfg(test)]
pub(crate) fn update(result: &mut ListOutput, key: &str, pretty: bool) {
    for _ in 0..8 {
        let measured = estimate(result, pretty);
        if result.value[key]["estimated_tokens"] == measured {
            break;
        }
        result.value[key]["estimated_tokens"] = json!(measured);
    }
}

/// Measures the exact selected list wire encoding, including its trailing newline.
pub(crate) fn measure(result: &ListOutput, toon: bool) -> usize {
    if toon {
        crate::toon_output::render_output(result).len().div_ceil(4)
    } else {
        result.stringify_read_json().len().div_ceil(4)
    }
}

/// Stabilizes a receipt in the requested wire encoding.
pub(crate) fn update_output(result: &mut ListOutput, toon: bool) {
    for _ in 0..8 {
        let measured = measure(result, toon);
        if result.value["read_output"]["estimated_tokens"] == measured {
            break;
        }
        result.value["read_output"]["estimated_tokens"] = json!(measured);
    }
}

/// Stabilizes current wire receipts while preserving estimates for an omitted intent result.
pub(crate) fn stabilize_orientation(result: &mut ListOutput, toon: bool) {
    for _ in 0..8 {
        let before = (
            result["context_intent"]["estimated_tokens"].clone(),
            result["read_output"]["estimated_tokens"].clone(),
        );
        stabilize_intent(result, toon);
        update_output(result, toon);
        if before
            == (
                result["context_intent"]["estimated_tokens"].clone(),
                result["read_output"]["estimated_tokens"].clone(),
            )
        {
            break;
        }
    }
}

/// Recomputes current context feasibility after projection changes, preserving omitted estimates.
pub(crate) fn stabilize_intent(result: &mut ListOutput, toon: bool) {
    if result["context_intent"]["result_omitted"] == true {
        return;
    }
    for _ in 0..8 {
        update_intent_estimate(result, toon);
        let before = result["context_intent"].clone();
        let measured = measure_intent(result, toon) as u64;
        result.value["context_intent"]["within_budget"] = json!(
            measured
                <= result["context_intent"]["token_budget"]
                    .as_u64()
                    .unwrap_or_default()
        );
        result.value["context_intent"]["declaration_feasible"] = json!(
            measured
                <= result["context_intent"]["declared_token_budget"]
                    .as_u64()
                    .unwrap_or_default()
        );
        if before == result["context_intent"] {
            break;
        }
    }
}

/// Measures intent delivery with the same suppressed row metadata as the wire.
pub(crate) fn measure_intent(result: &ListOutput, toon: bool) -> usize {
    let mut delivered = result.clone();
    if let Some(fields) = delivered.value.as_object_mut() {
        fields.shift_remove("row_contract");
    }
    measure(&delivered, toon)
}

/// Stabilizes the intent's self-referential estimate in its selected wire format.
pub(crate) fn update_intent_estimate(result: &mut ListOutput, toon: bool) {
    for _ in 0..8 {
        let measured = measure_intent(result, toon);
        if result["context_intent"]["estimated_tokens"] == measured {
            break;
        }
        result.value["context_intent"]["estimated_tokens"] = json!(measured);
    }
}

/// Stabilizes every receipt that can change the orientation delivery size before checking its ceiling.
fn update_orientation_output(result: &mut ListOutput, toon: bool) {
    if result["context_intent"].is_object() {
        stabilize_orientation(result, toon);
    } else {
        update_output(result, toon);
    }
}

/// Recursively compacts long strings using the published 240 UTF-16-unit ceiling.
///
/// The cut preserves surrogate pairs: ending on a high surrogate steps back one
/// UTF-16 unit so an astral character never becomes a lone surrogate escape
/// (published 2026.10.17+ contract, GH-1478). Already-malformed values keep the
/// lossless overrides that [`crate::ListOutput`] serialization retains.
pub(crate) fn compact_strings(value: &mut Value) -> bool {
    compact_strings_with_intent(value, false)
}

/// Compacts item values while preserving caller-owned declaration and cursor envelopes.
pub(crate) fn compact_strings_with_intent(value: &mut Value, preserve_intent: bool) -> bool {
    compact_strings_at(value, preserve_intent, true, None)
}

/// Recognizes the published suffix so repeated budgeting preserves the original omitted count.
fn already_compacted(text: &str) -> bool {
    let Some((prefix, omitted)) = text.rsplit_once("…[+") else {
        return false;
    };
    let Some(digits) = omitted.strip_suffix(" chars]") else {
        return false;
    };
    let units = prefix.encode_utf16().count();
    matches!(units, 239 | 240)
        && digits.starts_with(['1', '2', '3', '4', '5', '6', '7', '8', '9'])
        && digits
            .parse::<usize>()
            .ok()
            .and_then(|n| units.checked_add(n))
            .is_some_and(|total| total > 240)
}

/// Protects only envelope metadata, including opaque producer and output cursors.
fn compact_strings_at(
    value: &mut Value,
    preserve_intent: bool,
    envelope: bool,
    exact_row_key: Option<&str>,
) -> bool {
    match value {
        Value::String(text) if text.encode_utf16().count() > 240 && !already_compacted(text) => {
            let units = text.encode_utf16().take(240).collect::<Vec<_>>();
            let end = if (0xd800..=0xdbff).contains(&units[239]) {
                239
            } else {
                240
            };
            let omitted = text.encode_utf16().count() - end;
            *text = format!(
                "{}…[+{omitted} chars]",
                String::from_utf16_lossy(&units[..end])
            );
            true
        }
        Value::Array(rows) => rows.iter_mut().fold(false, |changed, row| {
            compact_strings_at(row, false, false, None) | changed
        }),
        Value::Object(map) => map.iter_mut().fold(false, |changed, (key, row)| {
            // Cursor names inside item metadata still follow the ordinary string budget.
            (!(key == "focus_row_states"
                || (envelope
                    && (matches!(key.as_str(), "next_cursor" | "output_cursor")
                        || (preserve_intent && key == "context_intent")
                        || exact_row_key == Some(key.as_str()))))
                && compact_strings_at(row, false, false, None))
                | changed
        }),
        _ => false,
    }
}

/// Lists arrays eligible for compaction, excluding immutable envelope metadata.
fn collections(
    value: &Value,
    pointer: &str,
    candidates: &mut Vec<(String, usize)>,
    preserve_intent: bool,
    exact_row_pointer: Option<&str>,
) {
    match value {
        Value::Array(rows) => {
            if rows.len() > 1 {
                candidates.push((pointer.to_owned(), rows.len()));
            }
            // Exact row collections may be shortened only between whole rows.
            if exact_row_pointer == Some(pointer) {
                return;
            }
            for (index, row) in rows.iter().enumerate() {
                collections(
                    row,
                    &format!("{pointer}/{index}"),
                    candidates,
                    preserve_intent,
                    exact_row_pointer,
                );
            }
        }
        Value::Object(map) => {
            for (key, row) in map {
                if pointer.is_empty()
                    && ((preserve_intent && key == "context_intent")
                        || matches!(
                            key.as_str(),
                            "applied_bound"
                                | "completeness"
                                | "budget_retention_policy"
                                | "continuation_contract"
                                | "continuation_kind"
                                | "continuation_path"
                                | "filters"
                                | "omission_receipt"
                                | "output_budget_truncation"
                                | "projection"
                                | "read_output"
                                | "read_session"
                                | "row_contract"
                                | "sorting"
                        ))
                {
                    continue;
                }
                collections(
                    row,
                    &format!("{pointer}/{}", key.replace('~', "~0").replace('/', "~1")),
                    candidates,
                    preserve_intent,
                    exact_row_pointer,
                );
            }
        }
        _ => {}
    }
}

/// Captured row snapshot and producer position before either ceiling removes rows.
struct Continuation {
    /// Read command owning the output cursor and receipt.
    command: &'static str,
    /// Selected suffix row count before applying amount or token ceilings.
    count: usize,
    /// Whole row-collection size for output continuation validation.
    total: usize,
    /// Already consumed prefix from an output continuation.
    offset: usize,
    /// Stable fingerprint of the full unmodified collection.
    fingerprint: String,
    /// Producer cursor envelope, when identity continuation can be rebased.
    producer: Option<Value>,
    /// Whether the producer cursor was already continuing this page.
    existing: bool,
    /// Original declaration feasibility for sizing replay candidates independently.
    intent_feasible: Option<bool>,
}

/// Moves an advertised producer boundary to the last row actually delivered.
fn rebase_producer(result: &mut Value, state: &Continuation) -> bool {
    let retained = result["items"].as_array().map_or(0, Vec::len);
    let rebased = retained < state.count && retained > 0 && state.producer.is_some();
    if rebased {
        let cursor = state.producer.clone().unwrap_or_default();
        let index = usize::try_from(cursor["after_index"].as_u64().unwrap_or_default())
            .unwrap_or(usize::MAX);
        let after_index = if state.existing {
            index - (state.count - retained)
        } else {
            index + state.offset + retained
        };
        let mut cursor = cursor;
        cursor["after_id"] = result["items"][retained - 1]["id"].clone();
        cursor["after_index"] = json!(after_index);
        result["next_cursor"] = json!(pagination::encode(&cursor));
    }
    rebased
}

/// Refreshes delivery counts, producer positions and budget recovery disclosure.
fn finalize(
    result: &mut Value,
    state: &Continuation,
    budget: usize,
    source: &str,
    hints: &[String],
    measured: usize,
    unbounded_amount: bool,
) {
    let retained = result["items"].as_array().map_or(0, Vec::len);
    if result.get("count").is_some() {
        result["count"] = json!(retained);
    }
    if result["read_output"]["rows_compacted"] != true {
        return;
    }
    let shrunk = retained < state.count;
    let rebased = rebase_producer(result, state);
    let continuation = shrunk.then(|| {
        let offset = state.offset + retained;
        let cursor = pagination::encode(&json!({"v":1,"c":state.command,"p":"items","o":offset,"n":state.total,"f":state.fingerprint}));
        json!({"path":"items","cursor":cursor,"retained_rows":retained,"remaining_rows":state.total-offset,"total_rows":state.total})
    });
    let mut migration = vec![format!(
        "{budget}-token: raise --output-budget{}",
        if continuation.is_some() {
            "; page --output-cursor"
        } else {
            ""
        }
    )];
    migration.extend_from_slice(hints);
    result["read_output"]["migration_hints"] = json!(migration);
    if let Some(continuation) = &continuation
        && !rebased
        && (!result["next_cursor"].is_string() || result["continuation_kind"] == "output_cursor")
    {
        result["next_cursor"] = continuation["cursor"].clone();
    }
    result["continuation_kind"] = json!(if rebased {
        "producer_cursor"
    } else if continuation.is_some() {
        "output_cursor"
    } else {
        "none"
    });
    let recovery = (budget.saturating_add(1).max(measured) * 5)
        .div_ceil(4)
        .div_ceil(100)
        * 100;
    let recovery_value = if let Some(continuation) = &continuation {
        json!({"cursor":continuation["cursor"],"cli":"--output-cursor","sdk":"outputCursor","mcp":"outputCursor"})
    } else {
        json!({"cli":format!("--output-budget {recovery}"),"sdk":{"outputBudget":recovery},"mcp":{"outputBudget":recovery}})
    };
    result["output_budget_truncation"] = json!({
        "reason":"output_budget_reached","budget_source":source,"budget_tokens":budget,
        "overridden_dimensions":if unbounded_amount {vec!["amount"]} else {vec![]},
        "compacted_row_paths":result["read_output"]["compacted_row_paths"],
        "continuation_cursor_rebased":rebased,"continuation_available":continuation.is_some(),
        "recovery_budget_multiplier":if continuation.is_some() {json!(1)} else {json!(json!(recovery).as_f64().unwrap_or_default() / json!(budget).as_f64().unwrap_or_default())},
        "continuations":continuation.into_iter().collect::<Vec<_>>(),
        "restore_with":if shrunk {"recovery".to_owned()} else {format!("Retry with --output-budget {recovery} because no declared row collection can be continued.")},
        "recovery":recovery_value
    });
}

/// Builds the dimension receipt from explicitly requested canonical and alias flags.
#[cfg(test)]
fn receipt(options: &ListOptions, default_budget: bool) -> Value {
    receipt_for(options, default_budget, "list")
}

/// Builds a receipt for a supported read command.
fn receipt_for(options: &ListOptions, default_budget: bool, command: &str) -> Value {
    receipt_for_encoding(
        options,
        default_budget,
        command,
        OrientationEncoding::default(),
    )
}

/// Encoding controls disclosed when the response ceiling binds.
#[derive(Clone, Copy, Default)]
pub(crate) struct OrientationEncoding {
    /// The command-local `--format` alias was used.
    pub format: bool,
    /// The inherited `--output-format` override was used.
    pub output_format: bool,
}

/// Discloses explicit encoding controls alongside the other requested dimensions.
fn receipt_for_encoding(
    options: &ListOptions,
    default_budget: bool,
    command: &str,
    encoding: OrientationEncoding,
) -> Value {
    let mut dimensions = Vec::new();
    let mut canonical = Vec::new();
    let mut aliases = Vec::new();
    let mut hints = Vec::new();
    if options.full || options.brief {
        dimensions.push("include");
        aliases.push(if options.full {
            "--full"
        } else if command == "context" {
            "--section"
        } else if command == "history" {
            "--compact"
        } else {
            "--brief"
        });
    }
    let legacy_limit = options
        .limit
        .as_deref()
        .is_some_and(|raw| crate::list::integer(raw, 1).is_ok());
    if options.output_limit.is_some() || legacy_limit || options.no_truncate {
        dimensions.push("amount");
    }
    if options.output_limit.is_some() {
        canonical.push("--output-limit");
    }
    if legacy_limit {
        aliases.push("--limit");
    } else if options.no_truncate {
        aliases.push("--no-truncate");
    }
    if options.output_budget.is_some() {
        dimensions.push("cost");
        canonical.push("--output-budget");
    } else if options.token_budget.is_some() {
        dimensions.push("cost");
    }
    if options.token_budget.is_some() {
        aliases.push("--token-budget");
    }
    if encoding.format || encoding.output_format {
        dimensions.push("encoding");
    }
    if encoding.output_format {
        canonical.push("--output-format");
    }
    if encoding.format {
        aliases.push("--format");
    }
    for alias in &aliases {
        hints.push(format!(
            "{alias} is a compatibility alias; prefer {}.",
            match *alias {
                "--full" => "--output-include full",
                "--brief" => "--output-include brief",
                "--compact" => "--output-include compact",
                "--section" => "--output-include <csv>",
                "--limit" => "--output-limit <n>",
                "--token-budget" => "--output-budget <tokens>",
                "--format" => "--output-format <toon|json>",
                _ => "--output-limit unbounded",
            }
        ));
    }
    let mut receipt =
        json!({"contract_version":1,"command":command,"requested_dimensions":dimensions});
    if default_budget {
        receipt["budget_source"] = json!("default");
        receipt["budget_tokens"] = json!(if options.toon { 4000 } else { 6000 });
    }
    receipt["precedence"] = json!(["canonical", "legacy", "intent", "default"]);
    if !canonical.is_empty() {
        receipt["canonical_options_used"] = json!(canonical);
    }
    for (key, value) in [
        ("legacy_aliases_used", json!(aliases)),
        ("migration_hints", json!(hints)),
        ("estimated_tokens", json!(0)),
        ("within_budget", json!(true)),
        ("strings_compacted", json!(false)),
        ("rows_compacted", json!(false)),
        ("result_omitted", json!(false)),
    ] {
        receipt[key] = value;
    }
    receipt
}

/// Applies canonical amount and cost controls and returns full bounded receipts.
#[cfg(test)]
pub(crate) fn apply(result: ListOutput, options: &ListOptions) -> Result<ListOutput, PmRustError> {
    apply_command(result, options, "list")
}

/// Applies the shared read-output contract with command-specific cursor ownership.
pub(crate) fn apply_command(
    result: ListOutput,
    options: &ListOptions,
    command: &'static str,
) -> Result<ListOutput, PmRustError> {
    apply_bound(result, options, command, None)
}

/// Applies output ceilings to delivered rows while validating against the original intent prefix.
pub(crate) fn apply_bound(
    mut result: ListOutput,
    options: &ListOptions,
    command: &'static str,
    binding: Option<&(usize, String)>,
) -> Result<ListOutput, PmRustError> {
    if options.toon {
        crate::toon_output::validate(&result)?;
    }
    let amount = bound(options.output_limit.as_deref())?;
    let mut budget = shared_budget(options)?;
    let default_budget = options.output_budget.is_none() && budget.is_some();
    let original_rows = result["items"].clone();
    let (length, snapshot) = binding.cloned().unwrap_or_else(|| {
        (
            original_rows.as_array().map_or(0, Vec::len),
            result.row_fingerprint(),
        )
    });
    let cursor = options
        .output_cursor
        .as_deref()
        .map(|raw| pagination::output_command(raw, length, &snapshot, command))
        .transpose()?;
    if result.get("budget_exceeded").is_some() || result.get("output_budget_exceeded").is_some() {
        return Ok(terminal_receipt(
            result,
            options,
            command,
            budget,
            default_budget,
            cursor.as_ref(),
        ));
    }
    // A replay is bound to the rows validated above. Account for the intent's
    // budget here so its final receipt cannot trigger a different row projection.
    if cursor.is_some()
        && options.output_budget.as_deref() != Some("unbounded")
        && let Some(intent_budget) = result["context_intent"]["token_budget"].as_u64()
    {
        let cap = usize::try_from(intent_budget).unwrap_or(usize::MAX);
        budget = Some(budget.map_or(cap, |limit| limit.min(cap)));
    }
    let amount_binds = amount.is_some_and(|limit| {
        original_rows
            .as_array()
            .is_some_and(|rows| rows.len() > limit)
    });
    if cursor.is_none()
        && !amount_binds
        && !(options.full && (options.output_limit.is_some() || options.output_budget.is_some()))
        && budget.is_none_or(|limit| measure(&result, options.toon) <= limit)
    {
        return Ok(result);
    }
    if let Some(cursor) = &cursor {
        let offset =
            usize::try_from(cursor["o"].as_u64().unwrap_or_default()).unwrap_or(usize::MAX);
        result.skip_rows(offset);
        // An admitted cursor has a producer row array. Reuse the captured
        // array here so the metadata and retained rows use the same offset.
        let rows = original_rows.as_array().into_iter().flatten();
        result.value["items"] = Value::Array(rows.skip(offset).cloned().collect());
    }
    let mut state = capture(&result, options, cursor.as_ref());
    state.command = command;
    state.total = length;
    if cursor.is_none() {
        state.fingerprint = snapshot;
    }
    if let Some(limit) = amount
        && let Some(rows) = result.value.get_mut("items").and_then(Value::as_array_mut)
        && rows.len() > limit
    {
        // Only a cursor that names the original last row can be moved back.
        if state.existing {
            state.producer = state
                .producer
                .filter(|cursor| cursor["after_id"] == rows[state.count - 1]["id"]);
        }
        rows.truncate(limit);
        apply_limit_receipt(&mut result.value, &state, limit, options);
    }
    if result.get("count").is_some() {
        result.value["count"] = json!(result["items"].as_array().map_or(0, Vec::len));
    }
    result.value["read_output"] = receipt_for(options, default_budget, command);
    refresh_list_budget(&mut result, options.toon, state.intent_feasible);
    if let Some(budget) = budget
        && measure(&result, options.toon) > budget
    {
        result = compact_budget(result, options, &state, budget, default_budget);
    }
    update_output(&mut result, options.toon);
    if result.get("context_intent").is_some() {
        crate::list_intent::stabilize(&mut result, options.toon);
    }
    Ok(result)
}

/// Discloses a safe continuation or the limit needed to recover this entire suffix.
/// Attach it before budget compaction so both renderers charge for recovery.
fn apply_limit_receipt(
    result: &mut Value,
    state: &Continuation,
    limit: usize,
    options: &ListOptions,
) {
    result["has_more"] = json!(true);
    result["truncated"] = json!(true);
    result["applied_bound"] = json!({"kind":"output_limit","source":"explicit","value":limit});
    if state.existing && rebase_producer(result, state) {
        return;
    }
    // A cursor past the withheld rows would skip them. List retains a null
    // cursor on the last page, while search omits the field altogether.
    match state.command {
        "list" => result["next_cursor"] = Value::Null,
        "search" => {
            result
                .as_object_mut()
                .map(|map| map.shift_remove("next_cursor"));
        }
        _ => return,
    }
    // A bounded intent can select a different row set when its receipt cost
    // changes. Raising the amount alone cannot promise to restore those rows.
    if options.intent.is_some() && options.output_budget.as_deref() != Some("unbounded") {
        return;
    }
    result["applied_bound"]["restore_with"] = json!("recovery");
    result["applied_bound"]["recovery"] = json!({
        "cli":format!("--output-limit {}", state.count),
        "sdk":{"outputLimit":state.count},
        "mcp":{"outputLimit":state.count}
    });
}

/// Resolves the canonical shared-output ceiling before cursor or amount compaction.
fn shared_budget(options: &ListOptions) -> Result<Option<usize>, PmRustError> {
    if options.output_budget.is_some() {
        bound(options.output_budget.as_deref())
    } else if options.full || options.no_truncate || options.token_budget.is_some() {
        Ok(None)
    } else {
        Ok(Some(if options.toon { 4000 } else { 6000 }))
    }
}

/// Delivers an omission receipt under the same limit as an ordinary response.
fn terminal_receipt(
    mut result: ListOutput,
    options: &ListOptions,
    command: &'static str,
    budget: Option<usize>,
    default_budget: bool,
    cursor: Option<&Value>,
) -> ListOutput {
    result.value["read_output"] = receipt_for(options, default_budget, command);
    result.value["read_output"]["within_budget"] = json!(false);
    result.value["read_output"]["result_omitted"] = json!(true);
    update_output(&mut result, options.toon);
    // A terminal triage receipt is the list command's recovery result, including
    // when the requested budget cannot carry even that result.
    let terminal_triage = command == "list"
        && result["context_intent"]["intent"] == "triage"
        && result["context_intent"]["result_omitted"] == true;
    if !terminal_triage
        && let Some(budget) = budget.filter(|budget| measure(&result, options.toon) > *budget)
    {
        let mut state = capture(&result, options, cursor);
        state.command = command;
        result = compact_budget(result, options, &state, budget, default_budget);
        update_output(&mut result, options.toon);
    }
    result
}

/// Measures both receipts together when the cursor has fixed the row projection.
fn refresh_list_budget(result: &mut ListOutput, toon: bool, intent_feasible: Option<bool>) {
    if let Some(feasible) = intent_feasible {
        result.value["context_intent"]["declaration_feasible"] = json!(feasible);
    }
    // Terminal omissions have already returned through terminal_receipt.
    if result["context_intent"].is_object() {
        for _ in 0..8 {
            let estimate = json!(measure(result, toon));
            let estimates = [
                &result["read_output"]["estimated_tokens"],
                &result["context_intent"]["estimated_tokens"],
            ];
            if estimates == [&estimate; 2] {
                break;
            }
            result.value["read_output"]["estimated_tokens"] = estimate.clone();
            result.value["context_intent"]["estimated_tokens"] = estimate;
        }
    } else {
        update_output(result, toon);
    }
}

/// Retains an array prefix and updates producer row limits before finalization.
fn retain(result: &mut Value, pointer: &str, rows: &[Value], count: usize) {
    if let Some(value) = result.pointer_mut(pointer) {
        *value = json!(&rows[..count]);
    }
    if pointer == "/items" {
        result["applied_limit"] = json!(count);
    }
}

/// Captures original row and producer state before recursive compaction.
fn capture(result: &Value, options: &ListOptions, cursor: Option<&Value>) -> Continuation {
    let rows = result["items"].clone();
    let existing = result["next_cursor"].is_string();
    let producer = result["next_cursor"]
        .as_str()
        .or(options.after.as_deref())
        .and_then(|raw| {
            let bytes =
                base64::Engine::decode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, raw)
                    .ok()?;
            let cursor: Value = crate::strict_json::from_slice(&bytes).ok()?;
            cursor["after_index"].as_u64()?;
            cursor["fingerprint"].as_str()?;
            Some(cursor)
        });
    Continuation {
        command: "list",
        count: rows.as_array().map_or(0, Vec::len),
        total: cursor.map_or_else(
            || rows.as_array().map_or(0, Vec::len),
            |cursor| {
                usize::try_from(cursor["n"].as_u64().unwrap_or_default()).unwrap_or(usize::MAX)
            },
        ),
        offset: cursor.map_or(0, |cursor| {
            usize::try_from(cursor["o"].as_u64().unwrap_or_default()).unwrap_or(usize::MAX)
        }),
        fingerprint: cursor.map_or_else(
            || pagination::collection(&rows),
            |cursor| cursor["f"].as_str().unwrap_or_default().to_owned(),
        ),
        producer,
        existing,
        intent_feasible: cursor
            .and_then(|_| result["context_intent"]["declaration_feasible"].as_bool()),
    }
}

/// Retains collection prefixes while the caller refreshes its command-specific receipts.
fn compact_collections(
    result: &mut ListOutput,
    toon: bool,
    budget: usize,
    preserve_intent: bool,
    exact_row_pointer: Option<&str>,
    mut finalize: impl FnMut(&mut ListOutput),
) {
    for _ in 0..64 {
        finalize(result);
        if measure(result, toon) <= budget {
            break;
        }
        let mut candidates = Vec::new();
        collections(
            &result.value,
            "",
            &mut candidates,
            preserve_intent,
            exact_row_pointer,
        );
        candidates.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let Some((pointer, length)) = candidates.first() else {
            break;
        };
        let values = result
            .pointer(pointer)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        result.value["read_output"]["rows_compacted"] = json!(true);
        let path = pointer[1..]
            .replace('/', ".")
            .replace("~1", "/")
            .replace("~0", "~");
        let mut paths = result["read_output"]["compacted_row_paths"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        // A selected collection either reaches the budget or is reduced to one
        // row, so it cannot be selected again in a later iteration.
        paths.push(json!(path));
        paths.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        result.value["read_output"]["compacted_row_paths"] = json!(paths);
        result.value["has_more"] = json!(true);
        result.value["truncated"] = json!(true);
        let mut low = 1;
        let mut high = length - 1;
        let mut retained = 1;
        while low <= high {
            let middle = usize::midpoint(low, high);
            retain(&mut result.value, pointer, &values, middle);
            finalize(result);
            if measure(result, toon) <= budget {
                retained = middle;
                low = middle + 1;
            } else {
                high = middle - 1;
            }
        }
        retain(&mut result.value, pointer, &values, retained);
    }
}

/// Versioned collection behavior and the source of the output ceiling.
#[derive(Clone, Copy)]
struct CompactionPolicy {
    /// Receipt spelling of the effective ceiling.
    source: &'static str,
    /// Protect declarations for delivery; historical projections are measured only.
    preserve_intent: bool,
}

/// Chooses the largest row collection and retains its largest feasible prefix.
fn compact_rows(
    result: &mut ListOutput,
    state: &Continuation,
    budget: usize,
    policy: CompactionPolicy,
    hints: &[String],
    measured: usize,
    options: &ListOptions,
) {
    let source = policy.source;
    let unbounded_amount = options.output_limit.as_deref() == Some("unbounded");
    let toon = options.toon;
    let finalize_rows = |page: &mut ListOutput| {
        finalize(
            &mut page.value,
            state,
            budget,
            source,
            hints,
            measured,
            unbounded_amount,
        );
        refresh_list_budget(page, toon, state.intent_feasible);
    };
    compact_collections(
        result,
        toon,
        budget,
        policy.preserve_intent,
        None,
        finalize_rows,
    );
    finalize(
        &mut result.value,
        state,
        budget,
        source,
        hints,
        measured,
        unbounded_amount,
    );
    refresh_list_budget(result, toon, state.intent_feasible);
}

/// Compacts content and discloses a snapshot-bound continuation or omission.
fn compact_budget(
    mut result: ListOutput,
    options: &ListOptions,
    state: &Continuation,
    budget: usize,
    default_budget: bool,
) -> ListOutput {
    let hints = result["read_output"]["migration_hints"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let measured = measure(&result, options.toon);
    let strings_compacted = compact_strings_with_intent(&mut result.value, true);
    // The pair-preserving cut (GH-1478) can no longer introduce a lone-surrogate
    // override during compaction, so the entry validation already proved the
    // envelope encodable and this pass cannot fail.
    result.value["read_output"]["strings_compacted"] = json!(strings_compacted);
    let source = if default_budget {
        "default"
    } else {
        "canonical"
    };
    let original = result["context_intent"].is_object().then(|| result.clone());
    compact_rows(
        &mut result,
        state,
        budget,
        CompactionPolicy {
            source,
            preserve_intent: true,
        },
        &hints,
        measured,
        options,
    );
    if measure(&result, options.toon) > budget {
        let legacy_estimate = original
            .map(|mut legacy| {
                compact_rows(
                    &mut legacy,
                    state,
                    budget,
                    CompactionPolicy {
                        source,
                        preserve_intent: false,
                    },
                    &hints,
                    measured,
                    options,
                );
                measure(&legacy, options.toon)
            })
            .unwrap_or_default();
        let omitted_estimate = measure(&result, options.toon).max(legacy_estimate);
        let mut minimal = receipt_for(options, default_budget, state.command);
        minimal["legacy_aliases_used"] = json!([]);
        minimal["migration_hints"] = json!([]);
        minimal["within_budget"] = json!(false);
        minimal["result_omitted"] = json!(true);
        minimal["omitted_result_estimated_tokens"] = json!(omitted_estimate);
        result = ListOutput::from(
            json!({"output_budget_exceeded":{"omitted_result":true,"reason":"requested_budget_infeasible","restore_with":"Unbounded","recovery":{"outputBudget":"unbounded"}},"read_output":minimal}),
        );
    }
    result
}

#[cfg(test)]
#[path = "../tests/support/read_output_unit.rs"]
mod tests;

/// Captured declared orientation row collection before budget compaction.
struct OrientationRows {
    /// Public dotted path used by continuation receipts.
    path: String,
    /// JSON pointer to the retained array.
    pointer: String,
    /// Original selected rows.
    rows: Vec<Value>,
    /// Snapshot fingerprint of the original declared collection.
    fingerprint: String,
}

/// Refreshes orientation counters and discloses any compacted declared collection.
fn finalize_orientation(
    result: &mut Value,
    states: &[OrientationRows],
    budget: usize,
    source: &str,
    hints: &[String],
    measured: usize,
    command: &str,
) {
    if command == "context" && result["summary"].is_object() {
        let mut states = json!({});
        let mut needs_states = false;
        let mut delivered = String::new();
        for key in ["high_level", "low_level", "blocked_fallback"] {
            let original = result["summary"]["focus_row_states"][key].as_str();
            let codes: String = result[key]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .map(|(index, row)| {
                    let default = match (row["status"] == "in_progress", row["blocked"] == true) {
                        (true, true) => b'I',
                        (true, false) => b'i',
                        (false, true) => b'O',
                        (false, false) => b'o',
                    };
                    let state = original
                        .and_then(|codes| codes.as_bytes().get(index))
                        .copied()
                        .unwrap_or(default);
                    needs_states |= state != default;
                    char::from(state)
                })
                .collect();
            delivered.push_str(&codes);
            states[key] = json!(codes);
        }
        let progress = delivered
            .bytes()
            .filter(|code| code.eq_ignore_ascii_case(&b'i'))
            .count();
        result["summary"]["returned_focus"] = json!({"active_items":delivered.len(),"in_progress":progress,"open":delivered.len()-progress,"blocked":delivered.bytes().filter(u8::is_ascii_uppercase).count()});
        if needs_states {
            result["summary"]["focus_row_states"] = states;
        } else {
            result["summary"]
                .as_object_mut()
                .map(|summary| summary.shift_remove("focus_row_states"));
        }
        result["summary"]["high_level"] =
            json!(result["high_level"].as_array().map_or(0, Vec::len));
        result["summary"]["low_level"] = json!(result["low_level"].as_array().map_or(0, Vec::len));
    }
    if command == "history" {
        let key = result["projection"]["row_key"].as_str().unwrap_or_default();
        result["count"] = json!(result[key].as_array().map_or(0, Vec::len));
    }
    if result["read_output"]["rows_compacted"] != true {
        return;
    }
    let continuations:Vec<_>=states.iter().filter_map(|state|{
        let retained=result.pointer(&state.pointer).and_then(Value::as_array).map_or(0,Vec::len);
        if retained>=state.rows.len(){return None;}
        let cursor=pagination::encode(&json!({"v":1,"c":command,"p":state.path,"o":retained,"n":state.rows.len(),"f":state.fingerprint}));
        Some(json!({"path":state.path,"cursor":cursor,"retained_rows":retained,"remaining_rows":state.rows.len()-retained,"total_rows":state.rows.len()}))
    }).collect();
    let primary = continuations.first();
    let mut migration = vec![format!(
        "{budget}-token: raise --output-budget{}",
        if primary.is_some() {
            "; page --output-cursor"
        } else {
            ""
        }
    )];
    migration.extend_from_slice(hints);
    result["read_output"]["migration_hints"] = json!(migration);
    if let Some(primary) = primary
        && (!result["next_cursor"].is_string() || result["continuation_kind"] == "output_cursor")
    {
        result["next_cursor"] = primary["cursor"].clone();
    }
    result["continuation_kind"] = json!(if primary.is_some() {
        "output_cursor"
    } else {
        "none"
    });
    let recovery = measured
        .max(budget.saturating_add(1))
        .saturating_mul(5)
        .div_ceil(4)
        .div_ceil(100)
        * 100;
    let recovery_value=primary.map_or_else(||json!({"cli":format!("--output-budget {recovery}"),"sdk":{"outputBudget":recovery},"mcp":{"outputBudget":recovery}}),|primary|json!({"cursor":primary["cursor"],"cli":"--output-cursor","sdk":"outputCursor","mcp":"outputCursor"}));
    result["output_budget_truncation"] = json!({"reason":"output_budget_reached","budget_source":source,"budget_tokens":budget,"overridden_dimensions":[],"compacted_row_paths":result["read_output"]["compacted_row_paths"],"continuation_cursor_rebased":false,"continuation_available":primary.is_some(),"recovery_budget_multiplier":if primary.is_some(){json!(1)}else{json!(json!(recovery).as_f64().unwrap_or_default()/json!(budget).as_f64().unwrap_or(1.0))},"continuations":continuations,"restore_with":if primary.is_some(){"recovery".to_owned()}else{format!("Retry with --output-budget {recovery} because no declared row collection can be continued.")},"recovery":recovery_value});
    if command == "history" {
        result["has_more"] = json!(result["next_cursor"].is_string());
    }
}

/// Applies the shared complete-response ceiling to orientation reads.
pub(crate) fn apply_orientation(
    result: ListOutput,
    options: &ListOptions,
    command: &'static str,
    row_keys: &[&str],
    explicit: Option<usize>,
) -> Result<ListOutput, PmRustError> {
    apply_orientation_with_encoding(
        result,
        options,
        command,
        row_keys,
        explicit,
        OrientationEncoding::default(),
    )
}

/// Applies the orientation ceiling and discloses explicitly requested encodings.
#[allow(clippy::too_many_lines)]
pub(crate) fn apply_orientation_with_encoding(
    mut result: ListOutput,
    options: &ListOptions,
    command: &'static str,
    row_keys: &[&str],
    explicit: Option<usize>,
    encoding: OrientationEncoding,
) -> Result<ListOutput, PmRustError> {
    if options.full {
        return Ok(result);
    }
    let budget = explicit.unwrap_or(if options.toon { 4000 } else { 6000 });
    let covered_intent = result["context_intent"]["command"] == "context"
        && result["context_intent"]["within_budget"] == true
        && result["context_intent"]["token_budget"].as_u64()
            == explicit.map(|budget| budget as u64);
    let intent_omitted = result["budget_exceeded"]["omitted_result"] == true;
    if !intent_omitted
        && (explicit.is_none() || covered_intent)
        && measure(&result, options.toon) <= budget
    {
        return Ok(result);
    }
    let source = if explicit.is_some() {
        "legacy"
    } else {
        "default"
    };
    let mut receipt = receipt_for_encoding(options, explicit.is_none(), command, encoding);
    if explicit.is_some() {
        let mut ordered = serde_json::Map::new();
        for key in ["contract_version", "command", "requested_dimensions"] {
            ordered.insert(key.to_owned(), receipt[key].clone());
        }
        ordered.insert("budget_source".to_owned(), json!(source));
        ordered.insert("budget_tokens".to_owned(), json!(budget));
        for (key, value) in receipt.as_object().into_iter().flatten() {
            if !ordered.contains_key(key) {
                ordered.insert(key.clone(), value.clone());
            }
        }
        receipt = Value::Object(ordered);
    }
    if intent_omitted {
        receipt["within_budget"] = json!(false);
        receipt["result_omitted"] = json!(true);
    }
    let refusal_receipt = receipt.clone();
    if covered_intent {
        for key in ["budget_source", "budget_tokens"] {
            receipt.as_object_mut().map(|map| map.shift_remove(key));
        }
    }
    let states: Vec<_> = row_keys
        .iter()
        .map(|path| {
            let pointer = format!("/{}", path.replace('.', "/"));
            let rows = result
                .pointer(&pointer)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut value = json!({"path":path,"value":rows});
            value.sort_all_objects();
            let fingerprint =
                pagination::collection_bytes(crate::stringify_json(&value, false).as_bytes());
            OrientationRows {
                path: (*path).to_owned(),
                pointer,
                rows,
                fingerprint,
            }
        })
        .collect();
    let hints: Vec<_> = receipt["migration_hints"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    result.value["read_output"] = receipt;
    update_orientation_output(&mut result, options.toon);
    let measured = measure(&result, options.toon);
    if measured > budget {
        let original = result["context_intent"].is_object().then(|| result.clone());
        let focus_row_states = result["summary"]["focus_row_states"].clone();
        // A compatibility projection is measured only after delivery is impossible;
        // its compacted declaration is never returned to a caller.
        let exact_diff = command == "history";
        let compact = |target: &mut ListOutput, preserve_intent: bool| {
            let changed = if exact_diff {
                compact_strings_at(&mut target.value, preserve_intent, true, Some("diff"))
            } else {
                compact_strings_with_intent(&mut target.value, preserve_intent)
            };
            target.value["read_output"]["strings_compacted"] = json!(changed);
            compact_collections(
                target,
                options.toon,
                budget,
                preserve_intent,
                exact_diff.then_some("/diff"),
                |page| {
                    let value = &mut page.value;
                    // Binary-search probes can grow after a fitting shorter prefix.
                    // Always classify from the captured full response, never a prior probe.
                    if focus_row_states.is_object() {
                        value["summary"]["focus_row_states"] = focus_row_states.clone();
                    }
                    finalize_orientation(value, &states, budget, source, &hints, measured, command);
                    update_orientation_output(page, options.toon);
                },
            );
            update_orientation_output(target, options.toon);
        };
        compact(&mut result, true);
        if measure(&result, options.toon) > budget {
            let legacy_estimate = original
                .map(|mut legacy| {
                    compact(&mut legacy, false);
                    measure(&legacy, options.toon)
                })
                .unwrap_or_default();
            let omitted = measure(&result, options.toon).max(legacy_estimate);
            let mut minimal = refusal_receipt;
            minimal
                .as_object_mut()
                .map(|map| map.shift_remove("compacted_row_paths"));
            minimal["legacy_aliases_used"] = json!([]);
            minimal["migration_hints"] = json!([]);
            minimal["estimated_tokens"] = json!(0);
            minimal["within_budget"] = json!(false);
            minimal["strings_compacted"] = json!(false);
            minimal["rows_compacted"] = json!(false);
            minimal["result_omitted"] = json!(true);
            minimal["omitted_result_estimated_tokens"] = json!(omitted);
            result = ListOutput::from(
                json!({"output_budget_exceeded":{"omitted_result":true,"reason":"requested_budget_infeasible","restore_with":"Unbounded","recovery":{"outputBudget":"unbounded"}},"read_output":minimal}),
            );
        }
    }
    update_orientation_output(&mut result, options.toon);
    if options.toon {
        crate::toon_output::validate(&result)?;
    }
    Ok(result)
}
