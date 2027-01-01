//! `pm-rust` command-line interface.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use pm_rust::invocation::Invocation;
use pm_rust::refusal;

use clap::Parser;
use pm_rust::cli::{Cli, CollectionArgs, Command, OwnershipArgs};
#[cfg(test)]
use pm_rust::cli::{CloseArgs, SelectionArgs};
use pm_rust::{
    AuthorIdentity, CloseItem, CommentItem, CreateItem, CreateResult, ItemFilter, ListOptions,
    MutationResult, OwnershipItem, OwnershipOptions, SelectionOptions, UpdateItem, Workspace,
};
use serde::Serialize;

/// Writes one pretty JSON response to the process standard output stream.
fn write_json(value: &impl Serialize) -> Result<(), Box<dyn std::error::Error>> {
    let mut stdout = std::io::stdout().lock();
    write_json_to(&mut stdout, value)?;
    Ok(())
}

/// Serializes one response to a caller-supplied writer and flushes it.
fn write_json_to(
    writer: &mut dyn Write,
    value: &impl Serialize,
) -> Result<(), Box<dyn std::error::Error>> {
    pm_rust::write_pretty_json(&mut *writer, value)?;
    writer.write_all(b"\n")?;
    writer
        .flush()
        .map_err(|error| -> Box<dyn std::error::Error> { Box::new(error) })
}

/// Writes a complete session frame and propagates codec, pipe and flush failures.
fn write_session_page_to(
    writer: &mut dyn std::io::Write,
    page: &pm_rust::SessionPage,
    json: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let bytes = if json {
        let mut bytes = pm_rust::stringify_json(page, false);
        bytes.push('\n');
        bytes
    } else {
        page.stringify_toon()?
    };
    writer.write_all(bytes.as_bytes())?;
    writer.flush()?;
    Ok(())
}

#[cfg(test)]
#[path = "../tests/support/main_unit.rs"]
mod tests;

#[cfg(all(test, any(unix, windows)))]
#[path = "../tests/support/native_path.rs"]
mod test_native_path;

/// Checks stdin with bounded admission and renders a compact receipt or typed refusal.
fn run_adapter_check(
    reader: &mut dyn std::io::Read,
    writer: &mut dyn Write,
    json: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut bytes = Vec::new();
    reader
        .take((pm_rust::native_adapter::NATIVE_ADAPTER_MAX_TRANSCRIPT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    let result = pm_rust::native_adapter::check_adapter_transcript(&bytes);
    let value = match &result {
        Ok(value) => value.clone(),
        Err(error) => serde_json::json!({"ok": false, "refusal": error}),
    };
    let output = pm_rust::ListOutput::from(value);
    write_adapter_receipt_to(writer, &output, json)?;
    result?;
    Ok(())
}

/// Writes a compact ABI receipt, propagating codec, pipe and flush failures.
fn write_adapter_receipt_to(
    writer: &mut dyn Write,
    output: &pm_rust::ListOutput,
    json: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let rendered = if json {
        pm_rust::stringify_json(output, false)
    } else {
        pm_rust::stringify_toon(output)?
    };
    write_encoded_frame_to(writer, &rendered)
}

/// Writes one already-encoded page and propagates every pipe/newline/flush failure.
fn write_encoded_frame_to(
    writer: &mut dyn Write,
    rendered: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    writer.write_all(rendered.as_bytes())?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

/// Renders an admitted response and propagates unexpected codec, bound and delivery failures.
fn write_discovery_to(
    writer: &mut dyn Write,
    response: Result<pm_rust::discovery::DiscoveryResponse, pm_rust::discovery::DiscoveryRefusal>,
    json: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let rendered = response?.render(json)?;
    write_encoded_frame_to(writer, &rendered)
}

/// Dispatches one parsed command using process-owned standard streams.
fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    run_with_io(
        cli,
        &mut std::io::stdin().lock(),
        &mut std::io::stdout().lock(),
    )
}

/// Opens the tracker an explicit path names, or searches from the current folder.
fn open_workspace(path: &Path, explicit: bool) -> Result<Workspace, pm_rust::PmRustError> {
    if explicit {
        Workspace::select(path)
    } else {
        Workspace::discover(path)
    }
}

/// Dispatches workspace commands or an adapter check with caller-owned streams.
#[allow(clippy::too_many_lines)]
fn run_with_io(
    cli: Cli,
    reader: &mut dyn Read,
    writer: &mut dyn Write,
) -> Result<(), Box<dyn std::error::Error>> {
    let explicit = Invocation::parse(&raw_invocation()).scope().is_some();
    let discover = || open_workspace(&cli.workspace, explicit);
    let discover_query = || Workspace::discover_for_query(&cli.workspace, explicit);
    match cli.command {
        Command::Capabilities {
            protocol,
            operation,
            output_bytes,
            adapter,
            json,
        } => {
            let request = pm_rust::discovery::DiscoveryRequest::from_cli(
                protocol,
                operation,
                output_bytes,
                adapter.as_deref(),
            )?;
            let response = pm_rust::discovery::discover_capabilities(&request);
            write_discovery_to(writer, response, json)?;
        }
        Command::PreviewItemMutations { json } => {
            let mut bytes = Vec::new();
            reader
                .take(
                    pm_rust::admission::ADMISSION_LIMITS.input_bytes as u64
                        + u64::from(pm_rust::admission::ADMISSION_LIMITS.over_limit_probe_bytes),
                )
                .read_to_end(&mut bytes)
                .map_err(|_| pm_rust::admission::AdmissionRefusal {
                    code: "admission_input",
                    required: "Provide readable bounded JSON on stdin and retry.",
                    limits: pm_rust::admission::ADMISSION_LIMITS,
                })?;
            let batch = pm_rust::admission::AdmissionBatch::from_json(&bytes)?;
            let workspace = discover().map_err(|_| pm_rust::admission::AdmissionRefusal {
                code: "admission_source",
                required: "Select a readable native tracker with settings.json.",
                limits: pm_rust::admission::ADMISSION_LIMITS,
            })?;
            // One refusal boundary: the stdin count is re-measured inside the same result.
            let preview = workspace
                .preview_item_mutations(&batch)
                .and_then(|preview| preview.with_input_bytes(bytes.len()))?;
            let output = pm_rust::ListOutput::from(serde_json::json!(preview));
            write_adapter_receipt_to(writer, &output, json)?;
        }
        Command::Explain {
            read: _,
            full,
            max_entries,
            max_bytes,
            json,
        } => {
            let workspace = discover().map_err(|_| pm_rust::QueryCostRefusal::Source)?;
            let plan = workspace.explain_list(&pm_rust::QueryCostRequest {
                projection: if full {
                    pm_rust::QueryProjection::Full
                } else {
                    pm_rust::QueryProjection::Brief
                },
                max_entries,
                max_bytes,
            })?;
            let output = pm_rust::ListOutput::from(serde_json::json!(plan));
            write_adapter_receipt_to(writer, &output, json)?;
        }
        Command::Changes {
            cursor,
            limit,
            output_bytes,
            cancel_file,
            json,
        } => {
            let request = pm_rust::changes::ChangeRequest {
                cursor,
                limit,
                output_bytes,
            };
            let cancellation = pm_rust::SessionCancellation::default();
            if cancel_file.as_ref().is_some_and(|path| path.exists()) {
                cancellation.cancel();
            }
            let adapter =
                pm_rust::changes::LocalChangeAdapter::new(discover()?, cancellation.clone());
            let page = adapter.pull(&request)?;
            let rendered = if json {
                pm_rust::stringify_json(&page, false)
            } else {
                page.stringify_toon()
            };
            write_encoded_frame_to(writer, &rendered)?;
        }
        Command::AdapterCheck { json } => run_adapter_check(reader, writer, json)?,
        Command::ReadSession {
            timestamp,
            memory_bytes,
            page_items,
            output_tokens,
            cancel_file,
            json,
        } => {
            let workspace = discover()?;
            let cancellation = pm_rust::SessionCancellation::default();
            if cancel_file.as_ref().is_some_and(|path| path.exists()) {
                cancellation.cancel();
            }
            let limits = pm_rust::ReadSessionLimits {
                memory_bytes,
                page_items,
                output_tokens,
                toon: !json,
            };
            let mut session = workspace.read_session(
                &limits,
                cancellation.clone(),
                &timestamp.unwrap_or_else(pm_rust::current_timestamp),
            )?;
            let mut stdout = std::io::stdout().lock();
            loop {
                if cancel_file.as_ref().is_some_and(|path| path.exists()) {
                    cancellation.cancel();
                }
                let Some(page) = session.next_page()? else {
                    break;
                };
                write_session_page_to(&mut stdout, &page, json)?;
            }
            return Ok(());
        }
        Command::Assurance {
            action,
            kind,
            id,
            output_budget,
            output_limit,
            output_cursor,
            json,
        } => {
            let workspace = discover()?;
            let id = if action == "show" {
                Some(id.ok_or_else(|| pm_rust::PmRustError::InvalidReadRequest {
                    reason: "assurance show requires an id".to_owned(),
                })?)
            } else {
                None
            };
            let result = workspace.assurance_read(
                &kind,
                id.as_deref(),
                &ListOptions {
                    output_budget,
                    output_limit,
                    output_cursor,
                    toon: !json,
                    ..ListOptions::default()
                },
            )?;
            return write_search_to(&mut std::io::stdout().lock(), &result, json);
        }
        Command::Context {
            intent,
            sections,
            activity_limit,
            limit,
            token_budget,
            depth,
            after,
            no_tags,
            no_extension_health,
            format,
            json,
            timestamp,
        } => {
            let workspace = discover_query()?;
            if format.is_some() && json {
                return Err(Box::new(pm_rust::PmRustError::CommandRefusal {
                    detail: "Cannot combine --json with --format markdown|toon".to_owned(),
                    exit_code: 2,
                    context: serde_json::json!({"surface":"context"}),
                }));
            }
            let now = timestamp.unwrap_or_else(pm_rust::current_timestamp);
            let result = workspace.context_for_cli(
                &pm_rust::ContextOptions {
                    intent,
                    sections,
                    activity_limit,
                    limit,
                    token_budget,
                    depth,
                    after,
                    no_tags,
                    no_extension_health,
                    toon: !json,
                },
                &now,
                format.is_some(),
            )?;
            return write_context_to(writer, &mut std::io::stderr().lock(), &result, json);
        }
        Command::History {
            id,
            limit,
            order,
            full,
            compact,
            provenance,
            provenance_summary,
            harness,
            agent_instance,
            provenance_filter,
            diff,
            field,
            verify,
            strict_exit,
            format,
            output_format,
            json,
        } => {
            let workspace = discover()?;
            if u8::from(full) + u8::from(compact) + u8::from(provenance) > 1 {
                return Err(Box::new(pm_rust::PmRustError::CommandRefusal {detail:"History projection options are mutually exclusive. Use --compact, --provenance, or --full.".to_owned(),exit_code:2,context:serde_json::json!({})}));
            }
            if strict_exit && !verify {
                return Err(Box::new(pm_rust::PmRustError::CommandRefusal {
                    detail:
                        "--strict-exit requires --verify (it gates on the verification result)."
                            .to_owned(),
                    exit_code: 2,
                    context: serde_json::json!({}),
                }));
            }
            let (result, json) = workspace.history_for_cli(
                &id,
                pm_rust::HistoryOptions {
                    limit,
                    order,
                    full,
                    compact,
                    provenance,
                    provenance_summary,
                    harness,
                    agent_instance,
                    provenance_filter,
                    diff,
                    field,
                    verify,
                    ..Default::default()
                },
                format.as_deref(),
                output_format.as_deref(),
                json,
            )?;
            write_search_to(writer, &result, json)?;
            if strict_exit && result["verification"]["ok"] == false {
                return Err(Box::new(pm_rust::PmRustError::HistoryVerificationFailed));
            }
        }
        Command::Deps {
            id,
            format,
            max_depth,
            direction,
            kind,
            cursor,
            collapse,
            summary,
            full,
            node_limit,
            edge_limit,
            token_budget,
            output_format,
            json,
        } => {
            let workspace = discover()?;
            let json = output_format
                .as_deref()
                .map_or(json, |format| format == "json");
            let result = workspace.deps(
                &id,
                &pm_rust::DepsOptions {
                    format,
                    max_depth,
                    direction,
                    kind,
                    cursor,
                    collapse,
                    summary,
                    full,
                    node_limit,
                    edge_limit,
                    token_budget,
                    toon: !json,
                },
            )?;
            return write_search_to(&mut std::io::stdout().lock(), &result, json);
        }
        Command::Search {
            query,
            limit,
            status,
            item_type,
            tag,
            after,
            output_cursor,
            output_budget,
            output_limit,
            json,
        } => {
            let workspace = discover()?;
            let result = workspace.search(
                &query.join(" "),
                &pm_rust::SearchOptions {
                    status,
                    item_type,
                    tag,
                    output: ListOptions {
                        limit,
                        after,
                        output_cursor,
                        output_budget,
                        output_limit,
                        toon: !json,
                        ..ListOptions::default()
                    },
                },
            )?;
            return write_search_to(&mut std::io::stdout().lock(), &result, json);
        }
        Command::Files(args) => run_collection(&discover()?, "files", args)?,
        Command::Docs(args) => run_collection(&discover()?, "docs", args)?,
        Command::Test(args) => run_collection(&discover()?, "tests", args)?,
        Command::List {
            json,
            output_budget,
            output_limit,
            brief,
            limit,
            offset,
            after,
            no_truncate,
            output_cursor,
            intent,
            token_budget,
            all,
            full,
            timestamp,
            status,
            item_type,
            id,
            parent,
            tag,
            sort,
            order,
        } => {
            let workspace = discover_query()?;
            let filters = ItemFilter {
                status,
                item_type,
                id,
            };
            {
                let now = timestamp.unwrap_or_else(pm_rust::current_timestamp);
                pm_rust::validate_timestamp(&now)?;
                let result = workspace.list_page(
                    &filters,
                    &ListOptions {
                        parent,
                        tag,
                        sort,
                        order,
                        toon: !json,
                        all,
                        full,
                        brief,
                        limit,
                        offset,
                        after,
                        no_truncate,
                        output_limit,
                        output_budget,
                        output_cursor,
                        intent,
                        token_budget,
                    },
                    &now,
                )?;
                write_list_to(&mut std::io::stdout().lock(), &result, json)?;
                if result.get("output_budget_exceeded").is_some()
                    || result.get("budget_exceeded").is_some()
                {
                    return Err(Box::new(pm_rust::PmRustError::OutputBudgetExceeded));
                }
            }
        }
        Command::Get { id } => write_json(&discover()?.get(&id)?)?,
        Command::Create {
            id,
            title,
            description,
            item_type,
            status,
            priority,
            tags,
            body,
            author,
            timestamp,
            message,
            force_stale_lock,
        } => {
            let workspace = discover()?;
            write_json(&create_payload(
                &workspace,
                CreateItem {
                    id,
                    title,
                    description,
                    item_type,
                    status,
                    priority,
                    // The argument parser already splits at commas; semicolons
                    // separate tags as well (GH-1882).
                    tags: tags
                        .iter()
                        .flat_map(|part| pm_rust::split_tag_csv(part))
                        .collect(),
                    body,
                    author,
                    timestamp,
                    message,
                    provenance_role: None,
                    force_stale_lock,
                },
            )?)?;
        }
        Command::Update {
            expect_hash,
            resolution,
            expected_result,
            actual_result,
            json,
            id,
            title,
            description,
            status,
            priority,
            tags_csv,
            body,
            author,
            timestamp,
            message,
            force_stale_lock,
        } => {
            let workspace = discover()?;
            let identity = scalar_identity(&workspace, author.as_deref())?;
            let author_resolved = author.is_none();
            let author = author.unwrap_or_else(|| identity.author.clone());
            let mut options = pm_rust::UpdateOptions {
                expect_hash: (!expect_hash.is_empty()).then(|| expect_hash.join(",")),
                resolution,
                expected_result,
                actual_result,
                author_resolved: false,
            };
            let plain = options == pm_rust::UpdateOptions::default();
            options.author_resolved = author_resolved;
            let result = update_payload(
                &workspace,
                &identity,
                &options,
                UpdateItem {
                    id,
                    title,
                    description,
                    status,
                    priority,
                    // A provided CSV value expresses replacement intent even
                    // when it normalizes to an empty tag list. Each segment is
                    // trimmed before the empty filter so `--tags "alpha, beta"`
                    // stores `beta`, not `" beta"`, and `--tags "alpha, "`
                    // stores only `alpha` rather than keeping a whitespace-only
                    // segment. Semicolons separate tags as well (GH-1882).
                    tags: tags_csv.map(|csv| pm_rust::split_tag_csv(&csv)),
                    body,
                    author,
                    timestamp,
                    message,
                    provenance_role: None,
                    force_stale_lock,
                },
            )?;
            if !json && plain {
                return write_json(&result);
            }
            let metadata = &result.item.metadata;
            let mut receipt = serde_json::json!({"id":metadata.id,"status":metadata.status,"changed_field_count":result.update_changed_field_count});
            if let Some(reason) = metadata.extra.get("close_reason") {
                receipt["close_reason"] = reason.clone();
            }
            if !result.warnings.is_empty() {
                receipt["warnings"] = serde_json::json!(result.warnings);
            }
            if let Some(released) = result.released_claim {
                receipt["released_claim"] = released;
            }
            write_close_receipt(&receipt, json)?;
        }
        Command::Comment {
            id,
            text,
            author,
            timestamp,
            message,
            force_stale_lock,
        } => {
            let workspace = discover()?;
            let identity = scalar_identity(&workspace, author.as_deref())?;
            let author = author.unwrap_or_else(|| identity.author.clone());
            write_json(&comment_payload(
                &workspace,
                &identity,
                &CommentItem {
                    id,
                    text,
                    author,
                    timestamp,
                    message,
                    provenance_role: None,
                    force_stale_lock,
                },
            )?)?;
        }
        Command::Claim {
            args,
            if_available,
            next,
            start,
            selection,
        } => {
            let workspace = discover()?;
            validate_claim_target(args.id.as_deref(), next, start, if_available)?;
            let (request, options) = ownership_request(&workspace, args, if_available)?;
            if next {
                return write_json(&workspace.claim_next(
                    &request,
                    &options,
                    &SelectionOptions {
                        item_type: selection.item_type,
                        tag: selection.tag,
                        priority: selection.priority,
                        parent: selection.parent,
                        sprint: selection.sprint,
                        release: selection.release,
                        assignee_filter: selection.assignee_filter,
                        include_decisions: selection.include_decisions,
                        include_gates: selection.include_gates,
                        include_containers: selection.include_containers,
                        max_attempts: selection.max_attempts,
                        start,
                    },
                )?);
            }
            if start {
                return write_json(&workspace.start_task(&request, &options)?);
            }
            return write_json(&workspace.claim_with_options(&request, &options)?);
        }
        Command::Release { args, pause } => {
            let workspace = discover()?;
            let (request, options) = ownership_request(&workspace, args, false)?;
            if pause {
                return write_json(&workspace.pause_task(&request, &options)?);
            }
            return write_json(&workspace.release_with_options(&request, &options)?);
        }
        Command::StartTask(args) => {
            let workspace = discover()?;
            let (mut request, options) = ownership_request(&workspace, args, false)?;
            request.provenance_role = None;
            return write_json(&workspace.start_task(&request, &options)?);
        }
        Command::PauseTask(args) => {
            let workspace = discover()?;
            let (mut request, options) = ownership_request(&workspace, args, false)?;
            request.provenance_role = None;
            return write_json(&workspace.pause_task(&request, &options)?);
        }
        Command::Close {
            id,
            text,
            reason,
            author,
            timestamp,
            force_stale_lock,
            fields,
        } => {
            let workspace = discover()?;
            let identity = scalar_identity(&workspace, author.as_deref())?;
            let author_resolved = author.is_none();
            let author = author.unwrap_or_else(|| identity.author.clone());
            if fields.release_assignment {
                pm_rust::reject_future_timestamp(timestamp.as_deref().unwrap_or_default())?;
            }
            let close_author = author.clone();
            let result = close_payload(
                &workspace,
                &identity,
                CloseItem {
                    id,
                    reason: text
                        .filter(|text| !text.is_empty())
                        .or_else(|| {
                            reason
                                .filter(|reason| !reason.trim().is_empty())
                                .or(fields.close_reason)
                        })
                        .unwrap_or_default(),
                    author,
                    timestamp,
                    provenance_role: None,
                    fields: pm_rust::CloseFields {
                        resolution: fields.resolution,
                        expected_result: fields.expected_result,
                        actual_result: fields.actual_result,
                        completed_at: fields.completed_at,
                        duplicate_of: fields.duplicate_of,
                        message: fields.message.clone(),
                        validate_close: fields.validate_close,
                        force: fields.force,
                        author_resolved,
                    },
                    force_stale_lock,
                },
            )?;
            let mut receipt = result.close_receipt.unwrap_or_default();
            project_close_receipt_scope(&mut receipt, &raw_invocation(), &cli.workspace);
            if fields.release_assignment {
                let release = release_after_close(
                    &workspace,
                    &OwnershipItem {
                        id: result.item.metadata.id.clone(),
                        author: close_author,
                        timestamp: Some(result.item.metadata.updated_at.clone()),
                        message: fields.message,
                        force: fields.force,
                        if_available: false,
                        provenance_role: Some("implementer".to_owned()),
                    },
                    identity,
                );
                return release.map_err(Into::into).and_then(|release| {
                    let reply =
                        close_release_receipt(&result.close_changed_fields, &receipt, &release);
                    write_close_receipt(&reply, fields.json)
                });
            }
            write_close_receipt(&receipt, fields.json)?;
        }
    }
    Ok(())
}

/// Composes two committed snapshots using the status observed by the last operation.
fn close_release_receipt(
    close_fields: &[String],
    close: &serde_json::Value,
    release: &pm_rust::OwnershipResult,
) -> serde_json::Value {
    let changed_count =
        close_release_changed_field_count(close_fields, release.changed_field_count);
    serde_json::json!({"id":release.id,"action":"close_task","close":close,"release":release,"status":release.status,"changed_field_count":changed_count})
}

/// Releases the assignment after close and reports the durable close if release fails.
fn release_after_close(
    workspace: &Workspace,
    request: &OwnershipItem,
    identity: AuthorIdentity,
) -> Result<pm_rust::OwnershipResult, pm_rust::PmRustError> {
    workspace
        .release_after_close_with_options(
            request,
            &OwnershipOptions {
                identity: Some(identity),
                ..OwnershipOptions::default()
            },
        )
        .map_err(|error| pm_rust::completed_step_failure(error, &request.id, "close"))
}

/// Resolves the collection author and renders the published receipt.
fn run_collection(
    workspace: &Workspace,
    key: &str,
    args: CollectionArgs,
) -> Result<(), Box<dyn std::error::Error>> {
    run_collection_with_cwd(workspace, key, args, std::env::current_dir())
}

/// Propagates an unavailable invocation directory before a collection can mutate storage.
fn run_collection_with_cwd(
    workspace: &Workspace,
    key: &str,
    args: CollectionArgs,
    cwd: std::io::Result<PathBuf>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut settings = pm_rust::strict_json::from_str(&std::fs::read_to_string(
        workspace.pm_root().join("settings.json"),
    )?)?;
    let identity = if args.add.is_empty() && args.remove.is_empty() && args.remove_index.is_empty()
    {
        None
    } else {
        warn_invalid_settings(&mut settings);
        Some(mutation_identity(
            args.author.as_deref(),
            settings["author_default"].as_str(),
        )?)
    };
    let result = workspace.collection_for_cli_with_artifact_cwd(
        &args.id,
        key,
        &pm_rust::CollectionOptions {
            add: args.add,
            remove: args.remove,
            remove_index: args.remove_index,
            author: identity
                .as_ref()
                .map(|identity| identity.author.clone())
                .unwrap_or_default(),
            identity,
            timestamp: args.timestamp,
            message: args.message,
            force: args.force,
            append_stable: args.append_stable,
            note: args.note,
            full_history: args.full_history,
            note_conflict: args.note_conflict,
        },
        &cwd?,
        args.artifact_cwd.as_deref(),
    )?;
    write_list_to(
        &mut std::io::stdout().lock(),
        &pm_rust::ListOutput::from(result),
        args.json,
    )
}

/// Writes search receipts before reporting an infeasible requested output budget.
fn write_search_to(
    mut writer: &mut dyn Write,
    result: &pm_rust::ListOutput,
    json: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    write_list_to(&mut writer, result, json)?;
    if result.get("output_budget_exceeded").is_some() {
        return Err(Box::new(pm_rust::PmRustError::OutputBudgetExceeded));
    }
    Ok(())
}

/// Projects successful closure guidance through the actual invocation scope.
fn project_close_receipt_scope(receipt: &mut serde_json::Value, raw: &[String], workspace: &Path) {
    if workspace.to_str().is_none() {
        return;
    }
    let scope = invocation_scope(raw);
    if let Some(values) = receipt["follow_up"]["suggested_command_args"].as_array() {
        let mut args = values
            .iter()
            .filter_map(serde_json::Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        strip_bootstrap_scope(&mut args);
        args.splice(0..0, scope.clone());
        set_recovery_command(&mut receipt["follow_up"], "suggested_command", &args);
        receipt["follow_up"]["suggested_command_args"] = serde_json::json!(args);
    }
    if receipt["completion"]["source"] == "close_time" {
        let mut args = scope;
        args.extend([
            "update".to_owned(),
            receipt["id"].as_str().unwrap_or_default().to_owned(),
            "--completed-at".to_owned(),
            "<ISO>".to_owned(),
        ]);
        if let Some(command) = render_recovery(&args) {
            receipt["completion"]["hint"] = serde_json::json!(format!(
                "completed_at defaults to the close time. If work finished earlier, correct it with {command}."
            ));
        } else {
            receipt["completion"]
                .as_object_mut()
                .and_then(|completion| completion.shift_remove("hint"));
        }
    }
}

/// Writes published compact closure output in the selected wire format.
fn write_close_receipt(
    value: &serde_json::Value,
    json: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    write_close_receipt_to(&mut std::io::stdout().lock(), value, json)
}

/// Writes closure receipts to a caller-provided stream and propagates flush failures.
fn write_close_receipt_to(
    writer: &mut dyn Write,
    value: &serde_json::Value,
    json: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    if json {
        return write_json_to(writer, value);
    }
    write_close_toon(writer, value, "")?;
    writer.flush()?;
    Ok(())
}

/// Renders compact mutation TOON scalars with the oracle's quoted string style.
fn write_close_toon(
    writer: &mut dyn Write,
    value: &serde_json::Value,
    indent: &str,
) -> std::io::Result<()> {
    if let Some(fields) = value.as_object() {
        for (key, value) in fields {
            if value.is_null() {
                continue;
            }
            if value.is_object() {
                writeln!(writer, "{indent}{key}:")?;
                write_close_toon(writer, value, &format!("{indent}  "))?;
            } else if value.is_array() {
                let mut field = serde_json::Map::new();
                field.insert(key.clone(), value.clone());
                // JSON values use infallible built-in serde serializers.
                let encoded = toon_format::encode_default(&serde_json::Value::Object(field))
                    .unwrap_or_default();
                for line in encoded.lines() {
                    writeln!(writer, "{indent}{line}")?;
                }
            } else {
                writeln!(
                    writer,
                    "{indent}{key}: {}",
                    pm_rust::stringify_json(value, false)
                )?;
            }
        }
    }
    Ok(())
}

/// Resolves bounded provenance once at the CLI mutation boundary.
fn mutation_identity(
    author: Option<&str>,
    configured: Option<&str>,
) -> Result<AuthorIdentity, pm_rust::PmRustError> {
    let environment = std::env::vars_os()
        .map(|(key, value)| {
            (
                key.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned(),
            )
        })
        .collect();
    let identity = AuthorIdentity::resolve(author, configured, &environment);
    let source = match (author, identity.source) {
        (Some(_), _) => "--author",
        (None, "asserted") => "PM_AUTHOR",
        _ => "default_author",
    };
    AuthorIdentity::validate_credentials(&identity.author, source)?;
    Ok(identity.for_collections(&environment))
}

/// Stamps explicit ownership requests with the published implementer role.
fn ownership_request(
    workspace: &Workspace,
    args: OwnershipArgs,
    if_available: bool,
) -> Result<(OwnershipItem, OwnershipOptions), Box<dyn std::error::Error>> {
    if let Some(author) = &args.author
        && author.trim().is_empty()
    {
        return Err(Box::new(pm_rust::PmRustError::InvalidMutationRequest {
            reason: "author must not be empty".to_owned(),
        }));
    }
    let settings = mutation_settings_for_cli(workspace)?;
    let identity = mutation_identity(args.author.as_deref(), settings["author_default"].as_str())?;
    let request = OwnershipItem {
        id: args.id.unwrap_or_default(),
        author: identity.author.clone(),
        timestamp: args.timestamp,
        message: args.message,
        force: args.force,
        if_available,
        provenance_role: Some("implementer".to_owned()),
    };
    Ok((
        request,
        OwnershipOptions {
            identity: Some(identity),
            release_bypass: false,
            start: false,
        },
    ))
}

/// Resolves scalar callers using exactly the ownership command's identity inputs.
fn scalar_identity(
    workspace: &Workspace,
    author: Option<&str>,
) -> Result<AuthorIdentity, Box<dyn std::error::Error>> {
    let settings = mutation_settings_for_cli(workspace)?;
    Ok(mutation_identity(
        author,
        settings["author_default"].as_str(),
    )?)
}

/// Reports a settings fallback once for a CLI mutation, including composed commands.
fn mutation_settings_for_cli(
    workspace: &Workspace,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let mut settings = read_cli_settings(workspace)?;
    warn_invalid_settings(&mut settings);
    Ok(settings)
}

/// Reads the bootstrap author settings with strict JSON admission.
fn read_cli_settings(
    workspace: &Workspace,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    Ok(pm_rust::strict_json::from_slice(&std::fs::read(
        workspace.pm_root().join("settings.json"),
    )?)?)
}

/// Places fallback warnings on stderr, leaving mutation receipts intact.
fn warn_invalid_settings(settings: &mut serde_json::Value) {
    if pm_rust::normalize_mutation_settings(settings) {
        const CODE: &str = "settings_read_invalid_schema";
        const MESSAGE: &str = "[pm] warning: settings_read_invalid_schema — invalid settings use defaults; run pm health for remediation.";
        if json_requested(&raw_invocation()) {
            eprintln!(
                "{}",
                serde_json::json!({"type":"warning","warnings":[CODE],"warning_details":[{"code":CODE,"message":MESSAGE}]})
            );
        } else {
            eprintln!("{MESSAGE}");
        }
    }
}

/// Creates one item, stamping the argv-derived implementer role.
fn create_payload(
    workspace: &Workspace,
    mut request: CreateItem,
) -> Result<CreateResult, Box<dyn std::error::Error>> {
    // The writer itself preserves its typed errors for malformed or unreadable settings.
    let _ = mutation_settings_for_cli(workspace);
    request.provenance_role = Some("implementer".to_owned());
    mutation_identity(Some(&request.author), None)?
        .with(|| workspace.create(request))
        .map_err(Into::into)
}

/// Applies one field update, stamping the argv-derived implementer role.
fn update_payload(
    workspace: &Workspace,
    identity: &AuthorIdentity,
    options: &pm_rust::UpdateOptions,
    mut request: UpdateItem,
) -> Result<MutationResult, Box<dyn std::error::Error>> {
    request.provenance_role = Some("implementer".to_owned());
    identity
        .with(|| workspace.update_with_options(request, options))
        .map_err(Into::into)
}

/// Appends one comment and indexes its CLI receipt without changing durable metadata.
fn comment_payload(
    workspace: &Workspace,
    identity: &AuthorIdentity,
    request: &CommentItem,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let outcome = identity.with(|| workspace.comment(request))?;
    indexed_comment_receipt(serde_json::to_value(&outcome)).map_err(Into::into)
}

/// Closes one item, stamping the argv-derived implementer role.
fn close_payload(
    workspace: &Workspace,
    identity: &AuthorIdentity,
    mut request: CloseItem,
) -> Result<MutationResult, Box<dyn std::error::Error>> {
    request.provenance_role = Some("implementer".to_owned());
    identity
        .with(|| workspace.close(request))
        .map_err(Into::into)
}

/// Normalizes bootstrap guards, collection notes and item namespaces for Clap.
fn native_arguments(mut args: Vec<std::ffi::OsString>) -> Vec<std::ffi::OsString> {
    if !args.iter().skip(1).any(|arg| {
        arg == "item"
            || arg == "--note"
            || arg == "history"
            || arg.as_encoded_bytes().starts_with(b"--expect-hash")
    }) {
        return args;
    }
    let raw = args
        .iter()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let invocation = Invocation::parse(&raw);
    // Move supported host options to the subcommand that declares them in Clap.
    // The original invocation still drives recovery output.
    if let Some(index) = invocation.command {
        let mut verb = index + 1;
        for option in invocation.options.iter().rev().filter(|option| {
            option.bootstrap
                && match raw[index].as_str() {
                    "update" => option.name == "expect-hash" && option.value.is_some(),
                    "history" => matches!(option.name, "json" | "output-format"),
                    _ => false,
                }
        }) {
            let width = option.end - option.start;
            args[option.start + 1..=verb].rotate_left(width);
            verb -= width;
        }
    }
    for option in invocation.options.iter().rev() {
        if option.name == "note"
            && option.end == option.start + 2
            && option.value.is_some_and(|value| value.starts_with('-'))
        {
            let value = args.remove(option.start + 2);
            args[option.start + 1].push("=");
            args[option.start + 1].push(value);
        }
    }
    if let Some(index) = invocation.command.map(|index| index + 1)
        && args.get(index).is_some_and(|arg| arg == "item")
    {
        match args.get(index + 1).and_then(|arg| arg.to_str()) {
            Some("deps" | "docs" | "files" | "test") => {
                args.remove(index);
            }
            Some("comments") => {
                args.remove(index);
                args[index] = "comment".into();
            }
            _ => {}
        }
    }
    args
}

/// Rejects ambiguous or missing claim targets before any mutation.
fn validate_claim_target(
    id: Option<&str>,
    next: bool,
    start: bool,
    if_available: bool,
) -> Result<(), pm_rust::PmRustError> {
    let suffix = if start { " --start" } else { "" };
    let refusal = if id.is_none() && !next {
        Some((
            if start {
                "pm claim --start needs an item id, or --next to start the next available item"
            } else {
                "Specify an item id or pass --next"
            },
            serde_json::json!({"code":"missing_required_argument","required":"Pass an item id, or --next to select the next available item.","next_steps":[format!("Retry as pm claim <id>{suffix}, or pm claim --next{suffix}.")]}),
        ))
    } else if start && id.is_some() && (next || if_available) {
        Some((
            "--start cannot be combined with --next or --if-available for an explicit item",
            serde_json::json!({"code":"invalid_argument_value","required":"Remove --next and --if-available when starting an explicit item.","next_steps":["Remove --next and --if-available, keep the explicit item ID and other supplied arguments, then retry."]}),
        ))
    } else {
        id.filter(|_| next).map(|id| (
            "Specify either an item id or --next, not both",
            serde_json::json!({"code":"ambiguous_option_combination","required":"Pass either an item id or --next.","next_steps":[format!("Retry as {} to claim that item, or drop the id to select with --next.",pm_rust::render_pm_command(["claim",id]))]}),
        ))
    };
    match refusal {
        Some((detail, context)) => Err(pm_rust::PmRustError::CommandRefusal {
            detail: detail.to_owned(),
            exit_code: 2,
            context,
        }),
        None => Ok(()),
    }
}

/// Resolves explicit wire encoding before the legacy JSON switch for error output.
fn json_requested(args: &[String]) -> bool {
    Invocation::parse(args).json_errors(args)
}

/// Resolves the tracker start path from raw arguments, mirroring the native parser.
///
/// The parser-refusal path cannot read the parsed workspace option, so the
/// same `--workspace`/`--pm-path`/`--path` spellings are scanned from the raw
/// command line, defaulting to the current directory like the parser does.
fn native_workspace_path<I, S>(args: I) -> PathBuf
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let mut values = args.into_iter();
    let mut prefix = vec![std::ffi::OsString::from("pm-rust")];
    while let Some(raw) = values.next() {
        let raw = raw.as_ref();
        let flags = ["--workspace", "--pm-path", "--path"];
        if flags.iter().any(|flag| raw == std::ffi::OsStr::new(flag)) {
            prefix.push(raw.to_owned());
            // Parser refusals reach this scanner only with a context command,
            // so a leading workspace flag always has a following argument.
            // Extend directly, retaining parser fallback for incomplete input.
            prefix.extend(
                values
                    .by_ref()
                    .take(1)
                    .map(|value| value.as_ref().to_owned()),
            );
        } else if flags.iter().any(|flag| {
            raw.as_encoded_bytes()
                .starts_with(format!("{flag}=").as_bytes())
        }) {
            prefix.push(raw.to_owned());
        } else {
            break;
        }
    }
    // Parse the same native workspace contract, preserving operator path bytes
    // in both separate and equals spellings. Command option values stay outside it.
    prefix.push("context".into());
    Cli::try_parse_from(prefix).map_or_else(|_| PathBuf::from("."), |cli| cli.workspace)
}

/// Preserves the published parser role when a context value names its global path option.
fn context_path_usage(args: &[String]) -> Option<(serde_json::Value, bool)> {
    if args.first().is_none_or(|command| command != "context") {
        return None;
    }
    let mut args = orientation_arguments(args);
    let index = args.windows(2).position(|pair| {
        matches!(
            pair[0].as_str(),
            "--activity-limit" | "--limit" | "--token-budget"
        ) && matches!(pair[1].split('=').next(), Some("--path" | "--pm-path"))
    })?;
    args[index + 1] = args[index + 1].replacen("--path", "--pm-path", 1);
    let separate_path = args[index + 1] == "--pm-path";
    let surface = if separate_path && args.get(index + 2).is_none() {
        "--pm-path"
    } else {
        args[index].as_str()
    };
    let metavar = if surface == "--pm-path" { "dir" } else { "n" };
    let detail = format!("error: option '{surface} <{metavar}>' argument missing");
    // Commander consumes the following token as the global path, even --json.
    let json = json_requested(&args)
        && !(separate_path && args.get(index + 2).is_some_and(|arg| arg == "--json"));
    let context = serde_json::json!({"code":"invalid_command_usage","required":"Use the command with valid arguments and options.","title":"Invalid command usage","examples":["pm --help","pm context --help"]});
    let mut payload = orientation_error_json(&detail, &context, &args, 2);
    payload["refusal"] = serde_json::json!({"surface":surface,"exit_code":2});
    if json {
        payload.as_object_mut().map(|map| map.shift_remove("why"));
    } else {
        payload["why"] = serde_json::json!("Commander validates CLI contracts before execution.");
    }
    Some((payload, json))
}

/// Resolves implicit scope while keeping every explicit tracker spelling intact.
fn refusal_tracker_scope(path: PathBuf, raw: &[String]) -> PathBuf {
    if Invocation::parse(raw).scope().is_some() {
        return path;
    }
    match Workspace::discover(&path) {
        Ok(workspace) => workspace.pm_root().to_path_buf(),
        Err(_) => path,
    }
}

/// Parses the command line and maps success or failure to the process exit code.
#[allow(clippy::too_many_lines)]
fn main() -> ExitCode {
    refusal::with_cli_projection(run_cli)
}

/// Parses and executes one invocation with isolated refusal credentials.
#[allow(clippy::too_many_lines)]
fn run_cli() -> ExitCode {
    let raw = raw_invocation();
    let args = published_read_arguments(&raw);
    if let Some((payload, json)) = context_path_usage(&args) {
        let scope = refusal_tracker_scope(native_workspace_path(std::env::args_os().skip(1)), &raw);
        let orientation = current_orientation_refusal(&payload);
        let payload = complete_scoped_refusal(&payload, &raw, Some(&scope));
        let mut stderr = std::io::stderr().lock();
        let _ = if json {
            write_json_to(&mut stderr, &payload)
        } else {
            write_readable_refusal_to(&mut stderr, &payload, false, orientation)
        };
        return ExitCode::from(2);
    }
    let cli = match Cli::try_parse_from(native_arguments(std::env::args_os().collect())) {
        Ok(cli) => cli,
        Err(error) => {
            let raw = raw_invocation();
            let invocation = Invocation::parse(&raw);
            // Clap can reject another option before normal identity validation runs.
            for option in invocation.options {
                if raw[option.start].split('=').next() == Some("--author")
                    && let Some(author) = option.value
                {
                    let _ = AuthorIdentity::validate_credentials(author, "asserted");
                }
            }
            let mut args = published_read_arguments(&raw);
            let orientation = Invocation::parse(&args)
                .command
                .filter(|&index| matches!(args[index].as_str(), "context" | "history" | "deps"));
            // Context only admits TOON through --format. Preserve the native
            // refusal envelope for deferred encodings and a missing value.
            let deferred_context_format = error.kind() == clap::error::ErrorKind::InvalidValue
                && orientation.is_some_and(|index| args[index] == "context")
                && matches!(
                    error.get(clap::error::ContextKind::InvalidArg),
                    Some(clap::error::ContextValue::String(argument))
                        if argument.split_ascii_whitespace().next() == Some("--format")
                );
            if (error.kind() == clap::error::ErrorKind::UnknownArgument || deferred_context_format)
                && let Some(index) = orientation
            {
                let command = args.remove(index);
                args.insert(0, command);
                let allowed = match args[0].as_str() {
                    "context" => vec![
                        "--for",
                        "--section",
                        "--activity-limit",
                        "--limit",
                        "--max-items",
                        "--token-budget",
                        "--token_budget",
                        "--depth",
                        "--after",
                        "--cursor",
                        "--no-tags",
                        "--no-extension-health",
                        "--format",
                        "--json",
                    ],
                    "history" => vec![
                        "--limit",
                        "--order",
                        "--full",
                        "--compact",
                        "--provenance",
                        "--provenance-summary",
                        "--harness",
                        "--agent-instance",
                        "--provenance-filter",
                        "--diff",
                        "--field",
                        "--verify",
                        "--strict-exit",
                        "--fail-on-warn",
                        "--format",
                        "--output-format",
                        "--json",
                    ],
                    _ => vec![
                        "--format",
                        "--max-depth",
                        "--direction",
                        "--kind",
                        "--cursor",
                        "--collapse",
                        "--summary",
                        "--full",
                        "--node-limit",
                        "--edge-limit",
                        "--token-budget",
                        "--output-format",
                        "--json",
                    ],
                };
                let flag = if deferred_context_format {
                    "--format"
                } else {
                    rejected_orientation_argument(&error, &args, &allowed)
                };
                let detail = format!(
                    "Native {} does not support {flag}; use the published pm CLI for this option.",
                    args[0]
                );
                let mut payload = orientation_error_json(
                    &detail,
                    &serde_json::json!({"code":"unsupported_native_option","required":"Use the published pm CLI for options outside the documented native slice.","title":"Unsupported native option","flag":flag,"value":flag}),
                    &args,
                    2,
                );
                // The published CLI reports stored settings diagnostics before
                // refusing; only context commands load context settings.
                let settings_warning = (args[0] == "context")
                    .then(|| native_workspace_path(std::env::args_os().skip(1)))
                    .and_then(|path| {
                        let explicit = Invocation::parse(&raw).scope().is_some();
                        open_workspace(&path, explicit).ok()
                    })
                    .and_then(|workspace| workspace.context_settings_warning());
                let mut stderr = std::io::stderr().lock();
                if !json_requested(&args)
                    && let Some(warning) = settings_warning
                {
                    let _ = write_settings_warning_to(&mut stderr, warning, false);
                }
                attach_settings_warning(&mut payload, settings_warning);
                let scope =
                    refusal_tracker_scope(native_workspace_path(std::env::args_os().skip(1)), &raw);
                let _ = write_command_refusal_to(
                    &mut stderr,
                    payload["detail"].as_str().unwrap_or_default(),
                    &serde_json::json!({}),
                    &args,
                    &payload,
                    Some(&scope),
                );
                return ExitCode::from(2);
            }
            // Keep Clap's bytes and statuses while allowing normal process teardown.
            // Immediate exit bypasses profile finalization on Windows.
            let diagnostic = error.render().to_string();
            let safe = refusal::diagnostic(&diagnostic, &raw);
            if safe == diagnostic {
                let _ = error.print();
            } else if error.use_stderr() {
                eprint!("{safe}");
            } else {
                print!("{safe}");
            }
            return if error.use_stderr() {
                ExitCode::from(2)
            } else {
                ExitCode::SUCCESS
            };
        }
    };
    let explicit = Invocation::parse(&raw).scope().is_some();
    let execution_settings_warning = matches!(cli.command, Command::Context { .. })
        .then(|| open_workspace(&cli.workspace, explicit).ok())
        .flatten()
        .and_then(|workspace| workspace.context_settings_warning());
    // Keep the parsed OS path for replay safety before diagnostics project argv lossily.
    let tracker_scope = cli.workspace.clone();
    match refusal::with_cli_tracker(explicit.then(|| tracker_scope.clone()), || run(cli)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let error = missing_item_refusal(error, &tracker_scope, explicit);
            let tracker_scope = refusal_tracker_scope(tracker_scope, &raw);
            // The budget receipt's writer already delivered its diagnostics.
            if matches!(
                error.downcast_ref::<pm_rust::PmRustError>(),
                Some(pm_rust::PmRustError::OutputBudgetExceeded)
            ) {
                return ExitCode::from(2);
            }
            if let Some(pm_rust::PmRustError::IdentityCredentials { identity_source }) =
                error.downcast_ref::<pm_rust::PmRustError>()
            {
                let args = published_read_arguments(std::env::args_os().skip(1));
                let _ = write_identity_refusal(
                    &mut std::io::stderr().lock(),
                    identity_source,
                    &error.to_string(),
                    &args,
                    &raw,
                    &tracker_scope,
                );
                return ExitCode::from(2);
            }
            let settings_warning = error
                .downcast_ref::<pm_rust::PmRustError>()
                .and_then(pm_rust::PmRustError::settings_warning)
                .or(execution_settings_warning);
            let args = published_read_arguments(std::env::args_os().skip(1));
            if !json_requested(&args)
                && let Some(warning) = settings_warning
            {
                let _ = write_settings_warning_to(&mut std::io::stderr().lock(), warning, false);
            }
            if let Some(refusal) = error.downcast_ref::<pm_rust::discovery::DiscoveryRefusal>() {
                let payload = serde_json::json!({"ok":false,"refusal":refusal,"exit_code":2});
                let _ = write_json_to(&mut std::io::stderr().lock(), &payload);
                return ExitCode::from(2);
            }
            if let Some(refusal) = error.downcast_ref::<pm_rust::admission::AdmissionRefusal>() {
                let payload = serde_json::json!({"ok":false,"code":refusal.code,"required":refusal.required,"limits":refusal.limits,"exit_code":2});
                let _ = write_json_to(&mut std::io::stderr().lock(), &payload);
                return ExitCode::from(2);
            }
            if let Some(refusal) = error.downcast_ref::<pm_rust::changes::ChangeRefusal>() {
                let payload = serde_json::json!({"ok":false,"code":refusal.code(),"required":refusal.to_string(),"exit_code":2});
                let _ = write_json_to(&mut std::io::stderr().lock(), &payload);
                return ExitCode::from(2);
            }
            if let Some(refusal) = error.downcast_ref::<pm_rust::QueryCostRefusal>() {
                let payload = serde_json::json!({"ok":false,"code":refusal.code(),"required":refusal.to_string(),"exit_code":2});
                let _ = write_json_to(&mut std::io::stderr().lock(), &payload);
                return ExitCode::from(2);
            }
            if let Some(refusal) = error.downcast_ref::<pm_rust::SessionRefusal>() {
                let payload = serde_json::json!({"code":refusal.code(),"detail":refusal.to_string(),"required":refusal.to_string(),"exit_code":2});
                let _ = write_json_to(&mut std::io::stderr().lock(), &payload);
                return ExitCode::from(2);
            }
            if matches!(
                error.downcast_ref::<pm_rust::PmRustError>(),
                Some(pm_rust::PmRustError::HistoryVerificationFailed)
            ) {
                return ExitCode::from(1);
            }
            if let Some(pm_rust::PmRustError::CommandRefusal {
                detail,
                exit_code,
                context,
            }) = error.downcast_ref::<pm_rust::PmRustError>()
            {
                let args = published_read_arguments(std::env::args_os().skip(1));
                let mut payload = command_error_json(detail, context, &args, *exit_code);

                attach_settings_warning(&mut payload, settings_warning);
                let mut stderr = std::io::stderr().lock();
                let _ = write_command_refusal_to(
                    &mut stderr,
                    detail,
                    context,
                    &args,
                    &payload,
                    Some(&tracker_scope),
                );
                return ExitCode::from(*exit_code);
            }
            if let Some(pm_rust::PmRustError::OwnershipRefusal { detail, context }) =
                error.downcast_ref::<pm_rust::PmRustError>()
            {
                let args = published_read_arguments(std::env::args_os().skip(1));
                let mut payload = ownership_error_json(detail, context, &args);
                attach_settings_warning(&mut payload, settings_warning);
                let mut stderr = std::io::stderr().lock();
                let _ = write_command_refusal_to(
                    &mut stderr,
                    detail,
                    context,
                    &args,
                    &payload,
                    Some(&tracker_scope),
                );
                return ExitCode::from(4);
            }
            if let Some(pm_rust::PmRustError::LockConflict { .. }) =
                error.downcast_ref::<pm_rust::PmRustError>()
            {
                let args = published_read_arguments(std::env::args_os().skip(1));
                let mut payload = ownership_error_json(
                    &error.to_string(),
                    &serde_json::json!({"code":"lock_conflict"}),
                    &args,
                );
                attach_settings_warning(&mut payload, settings_warning);
                let _ = write_json_to(
                    &mut std::io::stderr().lock(),
                    &complete_scoped_refusal(&payload, &raw, Some(&tracker_scope)),
                );
                return ExitCode::from(4);
            }
            if let Some(pm_rust::PmRustError::ReadCursor { code, detail }) =
                error.downcast_ref::<pm_rust::PmRustError>()
            {
                let args = published_read_arguments(std::env::args_os().skip(1));
                let mut payload = cursor_error_json(code, detail, &args);
                attach_settings_warning(&mut payload, settings_warning);
                let mut stderr = std::io::stderr().lock();
                let _ = write_command_refusal_to(
                    &mut stderr,
                    payload["detail"].as_str().unwrap_or_default(),
                    &serde_json::json!({}),
                    &args,
                    &payload,
                    Some(&tracker_scope),
                );
            } else {
                let _ = write_runtime_error_to(
                    &mut std::io::stderr().lock(),
                    error.as_ref(),
                    settings_warning,
                    json_requested(&args),
                );
            }
            ExitCode::from(2)
        }
    }
}

/// Retains Clap's rejected token, falling back only to unsupported option names.
fn rejected_orientation_argument<'a>(
    error: &'a clap::Error,
    args: &'a [String],
    allowed: &[&str],
) -> &'a str {
    let rejected = match error.get(clap::error::ContextKind::InvalidArg) {
        Some(clap::error::ContextValue::String(arg)) => Some(arg.as_str()),
        _ => None,
    };
    rejected
        .or_else(|| {
            Invocation::parse(args)
                .options
                .iter()
                .map(|option| args[option.start].as_str())
                .find(|arg| !allowed.contains(&arg.split('=').next().unwrap_or_default()))
        })
        .map_or("option", |arg| arg.split('=').next().unwrap_or_default())
}

/// Binds invalid-value examples to the addressed command and its single refused operand.
fn bind_recovery_examples(payload: &mut serde_json::Value) {
    if payload["code"] != "invalid_argument_value" {
        return;
    }
    let Some(values) = payload["recovery"]["normalized_args"].as_array() else {
        return;
    };
    let args: Vec<_> = values
        .iter()
        .filter_map(serde_json::Value::as_str)
        .map(str::to_owned)
        .collect();
    let invocation = Invocation::parse(&args);
    // Invalid-value payloads come from recognized command dispatch or its
    // parser. Bootstrap options may precede the command in normalized_args.
    let index = invocation.command.unwrap_or_default();
    let root = args.get(index).map_or("", String::as_str);
    // A recognized item dispatch includes its leaf. Joining the bounded path
    // also preserves item-level help for an incomplete invocation.
    let path = args
        .iter()
        .skip(index)
        .take(1 + usize::from(root == "item"))
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" ");
    let contracts =
        pm_rust::render_pm_command(["contracts", "--command", &path, "--flags-only", "--json"]);
    for example in payload["examples"].as_array_mut().into_iter().flatten() {
        if example == "pm contracts --command <command> --flags-only --json" {
            *example = serde_json::json!(contracts);
        }
    }
    let Some(domain) = payload["recovery"]["allowed_values"].as_array() else {
        return;
    };
    // Enum recovery consumes one value per occurrence.
    let flag = if payload["detail"] == "History --format must be one of json|toon" {
        "format"
    } else {
        payload["refusal"]["surface"]
            .as_str()
            .and_then(|surface| surface.strip_prefix("--"))
            .unwrap_or_default()
    };
    let mut matching = invocation.options.iter().filter(|opt| opt.name == flag);
    let retry = matching
        .next()
        .and_then(|opt| opt.value.map(|value| (opt, value)))
        .and_then(|(opt, value)| {
            let original = args[opt.start].as_str();
            let attachment = original.split_once('=');
            if matching.next().is_some()
                || (attachment.is_none() && value.starts_with('-'))
                || value.contains(['=', ',', ':', '\n'])
                || domain.iter().any(|allowed| allowed == value)
            {
                return None;
            }
            let replacement = if flag == "format"
                && invocation.options.iter().any(|opt| opt.name == "json")
                && domain.iter().any(|v| v == "json")
            {
                Some("json")
            } else {
                domain
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .find(|candidate| {
                        !candidate.is_empty()
                            && candidate.trim() == *candidate
                            && !candidate.starts_with('-')
                            && !candidate.contains(['=', ',', ':', '\r', '\n'])
                    })
            };
            replacement.and_then(|replacement| {
                let mut retry = args.clone();
                if let Some((key, _)) = attachment {
                    retry[opt.start] = format!("{key}={replacement}");
                } else {
                    replacement.clone_into(&mut retry[opt.start + 1]);
                }
                render_recovery(&retry)
            })
        });
    let help = pm_rust::render_pm_command([root, "--help"]);
    payload["examples"] = retry.map_or_else(
        || serde_json::json!([help, contracts]),
        |retry| serde_json::json!([retry, help]),
    );
}

/// Completes recovery for an invocation with a representable or implicit scope.
#[cfg(test)]
fn complete_refusal(payload: &serde_json::Value, raw: &[String]) -> serde_json::Value {
    complete_scoped_refusal(payload, raw, None)
}

/// Finalizes recovery against the original OS arguments before projecting diagnostics.
fn complete_scoped_refusal(
    source: &serde_json::Value,
    raw: &[String],
    tracker_scope: Option<&Path>,
) -> serde_json::Value {
    let mut payload = source.clone();
    let omission = recovery_omission(tracker_scope);
    if omission.is_some() {
        remove_unscoped_recovery(&mut payload);
    } else {
        preserve_refusal_scope(&mut payload, raw);
        bind_recovery_examples(&mut payload);
    }
    if omission.is_none() && payload["code"] == "item_revision_conflict" {
        refusal::revision_guidance(
            &mut payload,
            Some(&invocation_scope(raw)),
            json_requested(raw),
        );
    }
    if omission.is_none() && payload["code"] == "release_claim_ended_by_close" {
        // The pause ownership refusal supplies its storage ID together with
        // the holder and takeover guidance.
        let id = payload["item_id"].as_str().unwrap_or_default();
        let mut args = invocation_scope(raw);
        args.extend(["claim".to_owned(), id.to_owned(), "--force".to_owned()]);
        if let Some(author) = Invocation::parse(raw)
            .options
            .iter()
            .rev()
            .find(|opt| opt.name == "author")
            .and_then(|opt| opt.value)
        {
            let author = author.trim();
            if author.starts_with('-') {
                args.push(format!("--author={author}"));
            } else {
                args.extend(["--author".to_owned(), author.to_owned()]);
            }
        }
        let command = (!refusal::invocation_carries_credentials(&args))
            .then(|| render_recovery(&args))
            .flatten();
        payload["next_steps"][1] = command.map_or_else(
            || serde_json::json!("Take the item first with a coordinated pm claim --force as the same author on the same tracker only when that takeover is approved."),
            |command| serde_json::json!(format!(
                "Take the item first with a coordinated {command} only when that takeover is approved."
            )),
        );
    }
    refusal::redact(&mut payload, raw);
    if let Some(reason) = omission {
        use std::fmt::Write as _;
        let mut step = reason.to_owned();
        if let Some(completed) = completed_recovery_step(source) {
            let _ = write!(
                step,
                " The {completed} step already completed. Continue with the failed step only."
            );
        }
        let mut steps = payload["next_steps"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        steps.retain(|existing| {
            !matches!(
                existing.as_str(),
                Some(
                    refusal::SCOPE_LOSS_STEP
                        | refusal::ARGUMENT_LOSS_STEP
                        | refusal::STALE_LOCK_PREVIEW
                )
            )
        });
        steps.insert(0, step.into());
        payload["next_steps"] = steps.into();
    } else {
        complete_withheld_recovery(&mut payload, source, raw);
    }
    if payload["title"]
        .as_str()
        .is_some_and(|title| title.chars().count() > 120)
    {
        payload["title"] = serde_json::json!(format!(
            "{}...",
            payload["title"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(117)
                .collect::<String>()
        ));
    }
    payload
}

/// Checks the native argv before any diagnostic projection can qualify as recovery.
fn recovery_omission(tracker_scope: Option<&Path>) -> Option<&'static str> {
    if tracker_scope.is_some_and(|path| pm_rust::exact_recovery_arg(path.as_os_str()).is_none()) {
        return Some(refusal::SCOPE_LOSS_STEP);
    }
    std::env::args_os()
        .skip(1)
        .any(|arg| pm_rust::exact_recovery_arg(&arg).is_none())
        .then_some(refusal::ARGUMENT_LOSS_STEP)
}

const EXACT_RETRY_STEP: &str =
    "Use --json for the exact retry arguments in recovery.suggested_retry_args.";

/// Repairs guidance after scope and redaction have determined the available commands.
fn complete_withheld_recovery(
    payload: &mut serde_json::Value,
    source: &serde_json::Value,
    raw: &[String],
) {
    let invocation = Invocation::parse(raw);
    let command = invocation.command.map(|index| raw[index].as_str());
    let recovery = &payload["recovery"];
    let has_retry = recovery["suggested_retry"].is_string();
    let has_update = recovery["next_best_command"].is_string();
    let retry_withheld = !has_retry && source["recovery"]["suggested_retry_args"].is_array();
    let code = payload["code"].as_str().unwrap_or_default();
    let strict_close = code == "close_validation_missing_fields" && command != Some("update");
    let repeat_close = terminal_close_refusal(payload, command);
    let close_fallback = strict_close && (!has_update || retry_withheld);
    let mut steps = payload["next_steps"]
        .as_array()
        .cloned()
        .unwrap_or_default();

    if close_fallback {
        steps.retain(|step| {
            let text = step.as_str().unwrap_or_default();
            !text.contains("recovery.suggested_retry")
                && (has_update || !text.contains("recovery.next_best_command"))
        });
    }

    let advice = if (close_fallback
        || repeat_close
        || matches!(code, "linked_artifact_note_conflict" | "lock_conflict"))
        && !has_retry
        && recovery["suggested_retry_args"].is_array()
    {
        Some(EXACT_RETRY_STEP.to_owned())
    } else if close_fallback {
        Some(manual_close_recovery(recovery))
    } else if matches!(
        code,
        "duplicate_target_missing" | "duplicate_target_is_duplicate"
    ) && payload["examples"].as_array().is_some_and(Vec::is_empty)
    {
        Some("Locate the canonical item on the same tracker, then repeat close with --duplicate-of set to its ID.".to_owned())
    } else if code == "lock_conflict" && retry_withheld {
        Some(format!(
            "Wait for lock release, then repeat {} on the same tracker.",
            recovery_operation(raw, &invocation)
        ))
    } else {
        None
    };

    if let Some(advice) = advice {
        steps.insert(0, advice.into());
    }
    if close_fallback || !steps.is_empty() {
        payload["next_steps"] = steps.into();
    }
}

/// Names the missing close evidence flags when the UTF-8 retry cannot be rendered.
fn manual_close_recovery(recovery: &serde_json::Value) -> String {
    let missing = recovery["missing"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "Repeat close on the same tracker with {missing} filled in before any argument delimiter."
    )
}

/// Reads completion from both the structured receipt and the partial-failure explanation.
fn completed_recovery_step(source: &serde_json::Value) -> Option<&str> {
    source["recovery"]["completed_step"].as_str().or_else(|| {
        source["why"]
            .as_str()?
            .split_once(" completed for ")
            .map(|(step, _)| step)
    })
}

/// Describes an operation without interpolating its argument values.
fn recovery_operation(raw: &[String], invocation: &Invocation<'_>) -> String {
    let index = invocation.command.unwrap_or_default();
    let command = raw
        .get(index)
        .map_or("the original operation", String::as_str);
    let mut operation = match (command, raw.get(index + 1)) {
        ("item", Some(leaf)) => format!("item {leaf}"),
        (command, _) => command.to_owned(),
    };
    let flags = invocation
        .options
        .iter()
        .filter(|option| !option.bootstrap && !invocation.is_identity_or_format(option.start))
        .map(|option| raw[option.start].split('=').next().unwrap_or_default())
        .collect::<Vec<_>>();
    if !flags.is_empty() {
        operation.push_str(" with ");
        operation.push_str(&flags.join(", "));
    }
    operation
}

/// Renders identity admission failures without exposing a rejected identity value.
fn write_identity_refusal(
    writer: &mut dyn Write,
    source: &str,
    detail: &str,
    args: &[String],
    raw: &[String],
    scope: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut safe_args = args.to_vec();
    let supplied = Invocation::parse(args)
        .options
        .into_iter()
        .filter(|option| option.name == "author")
        .filter_map(|option| option.value.map(|value| (option.start, option.end, value)));
    for (start, end, value) in supplied {
        let safe = AuthorIdentity::redact_credentials(value);
        if end == start + 1 {
            safe_args[start] = format!("--author={safe}");
        } else {
            safe_args[start + 1] = safe.into_owned();
        }
    }
    let flag = source.starts_with("--");
    let setting = if source == "default_author" {
        "author_default"
    } else {
        source
    };
    let mut context = serde_json::json!({
        "code": "invalid_argument_value",
        "required": format!("Set {setting} to a plain name such as agent-a, with no URL userinfo (no user, password or token before the host)."),
        "next_steps": [format!("Rerun with {setting} set to a plain name.")]
    });
    if flag {
        context["flag"] = serde_json::json!(source);
    }
    let mut payload = ownership_error_json(detail, &context, &safe_args);
    payload["exit_code"] = serde_json::json!(2);
    let surface = if flag {
        source
    } else {
        args.first().map_or("command", String::as_str)
    };
    payload["refusal"] = serde_json::json!({"surface":surface,"exit_code":2});
    let mut scoped = payload.clone();
    if recovery_omission(Some(scope)).is_none() {
        preserve_refusal_scope(&mut scoped, raw);
    } else {
        remove_unscoped_recovery(&mut scoped);
    }
    let orientation = current_orientation_refusal(&payload);
    let mut payload = complete_scoped_refusal(&payload, raw, Some(scope));
    let other_arguments_redacted =
        payload["recovery"]["normalized_args"] != scoped["recovery"]["normalized_args"];
    let mut steps = payload["next_steps"]
        .as_array_mut()
        .map_or_else(Vec::new, std::mem::take);
    steps.retain(|step| step != refusal::RESTORE);
    if refusal::invocation_carries_credentials(raw) {
        steps.insert(0, serde_json::json!(format!("URL credentials in this invocation were replaced with [redacted]. Those in {setting} caused this refusal, so do not restore them: give {setting} a value without URL credentials, and restore any other redacted credentials before replaying.")));
    } else if other_arguments_redacted {
        steps.insert(0, serde_json::json!(format!("Correct {setting} with a plain name and check the other arguments before replaying: some were replaced with [redacted].")));
    }
    payload["next_steps"] = serde_json::Value::Array(steps);
    if json_requested(args) {
        write_json_to(writer, &payload)
    } else {
        payload["why"] = serde_json::json!(
            "pm enforces explicit, deterministic contracts for data and command semantics."
        );
        write_readable_refusal_to(writer, &payload, false, orientation)
    }
}

/// Extracts published recovery arguments, including any explicit tracker scope.
fn recovery_arguments(payload: &serde_json::Value) -> Vec<String> {
    payload["recovery"]["normalized_args"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .map(str::to_owned)
        .collect()
}

/// A repeat close reports a conflict with optional evidence recovery. Since GH-1904 the
/// published code is `terminal_state_conflict`.
fn terminal_close_refusal(payload: &serde_json::Value, command: Option<&str>) -> bool {
    command == Some("close")
        && payload["exit_code"] == 4
        && matches!(
            payload["code"].as_str(),
            Some("command_failed" | "terminal_state_conflict")
        )
}

/// Whether a refusal says that an id names no item.
fn missing_item(detail: &str) -> bool {
    detail.starts_with("Item ") && detail.ends_with(" not found")
}

/// Gives an unknown id the published refusal with the ids close to it.
fn missing_item_refusal(
    error: Box<dyn std::error::Error>,
    tracker: &Path,
    explicit: bool,
) -> Box<dyn std::error::Error> {
    let Some(pm_rust::PmRustError::ItemNotFound { id }) =
        error.downcast_ref::<pm_rust::PmRustError>()
    else {
        return error;
    };
    let refusal = open_workspace(tracker, explicit).map(|workspace| workspace.missing_item(id));
    refusal.map_or(error, Into::into)
}

/// A strict close over work that its own record says is not done yet.
fn unfinished_close_refusal(payload: &serde_json::Value) -> bool {
    matches!(
        payload["code"].as_str(),
        Some("close_validation_active_children" | "close_linked_test_failed")
    )
}

/// Escape untrusted prose without rewriting any executable recovery command.
fn escape_terminal_text(text: &str) -> String {
    use std::fmt::Write as _;
    let mut escaped = String::new();
    for ch in text.chars() {
        match ch {
            '\n' => escaped.push_str(r"\n"),
            '\r' => escaped.push_str(r"\r"),
            '\t' => escaped.push_str(r"\t"),
            c if c.is_control() => {
                let _ = write!(escaped, "\\x{:02x}", u32::from(c));
            }
            c => escaped.push(c),
        }
    }
    escaped
}

/// Escape only values displayed in a human close or guarded update refusal.
fn escape_mutation_display(payload: &mut serde_json::Value) {
    let escape = |value: &mut serde_json::Value| {
        *value = escape_terminal_text(value.as_str().unwrap_or_default()).into();
    };
    for key in ["title", "detail", "required", "why"] {
        if let Some(value) = payload.get_mut(key) {
            escape(value);
        }
    }
    for key in ["examples", "next_steps"] {
        if let Some(values) = payload
            .get_mut(key)
            .and_then(serde_json::Value::as_array_mut)
        {
            values.iter_mut().for_each(escape);
        }
    }
    if let Some(values) = payload
        .get_mut("recovery")
        .and_then(|recovery| recovery.get_mut("provided_fields"))
        .and_then(serde_json::Value::as_array_mut)
    {
        values.iter_mut().for_each(escape);
    }
}

/// Writes a command refusal using its requested encoding and published human fallback.
fn write_command_refusal_to(
    writer: &mut dyn Write,
    detail: &str,
    context: &serde_json::Value,
    args: &[String],
    payload: &serde_json::Value,
    tracker_scope: Option<&Path>,
) -> Result<(), Box<dyn std::error::Error>> {
    let command = Invocation::parse(args)
        .command
        .map(|index| args[index].as_str());
    let terminal_close = terminal_close_refusal(payload, command);
    let unfinished_close = unfinished_close_refusal(payload);
    let json = json_requested(args);
    // The published CLI prints the compact form only for the plain uninitialized-tracker
    // refusal; the rewrite that points to a tracker beside the working directory uses
    // the full readable refusal.
    let uninitialized =
        uninitialized_tracker(context) && context["title"] != "Tracker exists at a custom path";
    let structured = json
        || (context["code"] != "close_validation_missing_fields"
            && !unusable_tracker(context)
            && !terminal_close
            && !unfinished_close
            && !missing_item(detail)
            && context["flag"] != "--status"
            && !matches!(
                context["code"].as_str(),
                Some(
                    "item_revision_conflict"
                        | "expect_hash_invalid"
                        | "expected_revision_duplicate"
                )
            )
            && matches!(command, Some("create" | "update" | "comment" | "close")));
    let mut source = payload.clone();
    if !structured
        && let Some(why) = context["why"]
            .as_str()
            .filter(|why| why.contains("No rollback was performed."))
    {
        source["why"] = serde_json::json!(why);
    }
    let mut payload = complete_scoped_refusal(&source, &raw_invocation(), tracker_scope);
    if context["code"] == "unknown_error" && !json {
        writeln!(writer, "{}", payload["detail"].as_str().unwrap_or(detail))?;
        return Ok(());
    }
    if structured {
        write_json_to(writer, &payload)
    } else if uninitialized {
        let title = payload["title"].as_str().unwrap_or(detail);
        let retry = payload["recovery"]["suggested_retry"]
            .as_str()
            .map(|retry| format!("Run: {retry}\n"))
            .unwrap_or_default();
        let text = format!("Error: {title}\n{retry}Use --json for full recovery details.\n");
        writer.write_all(text.as_bytes()).map_err(Into::into)
    } else {
        if matches!(command, Some("close" | "update")) {
            escape_mutation_display(&mut payload);
        }
        write_readable_refusal_to(
            writer,
            &payload,
            terminal_close || unfinished_close,
            current_orientation_refusal(&source),
        )
    }
}

/// Detects invocations in advice, including embedded commands and links to command fields.
fn contains_recovery_command(text: &str) -> bool {
    static CLI: std::sync::OnceLock<clap::Command> = std::sync::OnceLock::new();
    let mut words = text
        .split(|ch: char| ch.is_whitespace() || "\"'`([{,:".contains(ch))
        .filter(|word| !word.is_empty())
        .peekable();
    while let Some(word) = words.next() {
        if matches!(word, "pm" | "pm-rust")
            && words.peek().is_some_and(|verb| {
                let cli = CLI.get_or_init(<Cli as clap::CommandFactory>::command);
                verb.starts_with('-')
                    || matches!(
                        *verb,
                        "<command>"
                            | "config"
                            | "contracts"
                            | "gc"
                            | "health"
                            | "history-repair"
                            | "item"
                            | "next"
                            | "restore"
                            | "search/list"
                    )
                    || cli.find_subcommand(verb).is_some()
            })
        {
            return true;
        }
        if matches!(
            word.trim_end_matches(['.', ')', ']']),
            "recovery.suggested_retry"
                | "recovery.suggested_retry_args"
                | "recovery.next_best_command"
        ) {
            return true;
        }
    }
    false
}

/// Drops replay values recursively while keeping independent facts and their original order.
fn retain_unscoped_value(key: &str, value: &mut serde_json::Value) -> bool {
    match value {
        serde_json::Value::String(text) => {
            !(key == "command"
                || key.ends_with("_command")
                || key == "suggested_retry"
                || contains_recovery_command(text))
        }
        serde_json::Value::Array(values) => {
            if key == "argv" || key.ends_with("_args") {
                return false;
            }
            let was_empty = values.is_empty();
            values.retain_mut(|value| retain_unscoped_value("", value));
            was_empty || !values.is_empty()
        }
        serde_json::Value::Object(fields) => {
            let was_empty = fields.is_empty();
            fields.retain(|key, value| retain_unscoped_value(key, value));
            was_empty || !fields.is_empty()
        }
        _ => true,
    }
}

/// Removes scoped commands and argv without losing the producer's facts or manual steps.
fn remove_unscoped_recovery(payload: &mut serde_json::Value) {
    for step in payload
        .get_mut("next_steps")
        .and_then(serde_json::Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if let Some(advice) = step
            .as_str()
            .and_then(|text| text.strip_suffix(refusal::STALE_LOCK_GC_SUFFIX))
        {
            *step = advice.into();
        }
    }
    payload.as_object_mut().into_iter().for_each(|fields| {
        fields.retain(|key, value| {
            !matches!(key.as_str(), "recovery" | "examples" | "next_steps")
                || retain_unscoped_value(key, value)
        });
    });
}

/// Whether a refusal reports an explicit path that holds no tracker yet.
fn uninitialized_tracker(context: &serde_json::Value) -> bool {
    matches!(
        context["code"].as_str(),
        Some("tracker_not_initialized" | "tracker_root_missing")
    )
}

/// Whether a refusal rejects the explicit tracker path itself.
fn unusable_tracker(context: &serde_json::Value) -> bool {
    uninitialized_tracker(context) || context["code"] == "tracker_root_not_directory"
}

/// Names the command that would initialize the selected tracker root.
fn uninitialized_error_json(
    detail: &str,
    context: &serde_json::Value,
    args: &[String],
    exit_code: u8,
) -> serde_json::Value {
    let mut payload = ownership_error_json(detail, context, args);
    let retry = context["recovery"]["suggested_retry_args"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    set_recovery_command(&mut payload["recovery"], "suggested_retry", &retry);
    payload["recovery"]["suggested_retry_args"] = serde_json::json!(retry);
    payload["exit_code"] = serde_json::json!(exit_code);
    let surface = Invocation::parse(args)
        .command
        .map(|index| index + usize::from(args[index] == "item"))
        .and_then(|index| args.get(index));
    payload["refusal"] = serde_json::json!({"surface":surface,"exit_code":exit_code});
    payload
}

/// Preserves ordinary command refusals and the published unhandled-error envelope.
fn command_error_json(
    detail: &str,
    context: &serde_json::Value,
    args: &[String],
    exit_code: u8,
) -> serde_json::Value {
    if context["recovery"]["token_budget"].is_object() {
        return context.clone();
    }
    if context["code"] == "unknown_error" {
        return unhandled_error_json(detail, exit_code);
    }
    if uninitialized_tracker(context) {
        return uninitialized_error_json(detail, context, args, exit_code);
    }
    if let Some(recovery) = context["recovery"]
        .as_object()
        .filter(|_| context["code"] == "invalid_query_cursor")
    {
        let mut payload = cursor_error_json("invalid_query_cursor", detail, args);
        let advice = recovery
            .get("suggested_retry")
            .or_else(|| context["next_steps"].get(0))
            .cloned();
        let steps = payload["next_steps"]
            .as_array()
            .into_iter()
            .flatten()
            .cloned()
            .chain(advice)
            .collect::<Vec<_>>();
        payload["next_steps"] = serde_json::json!(steps);
        for (key, value) in recovery {
            payload["recovery"][key] = value.clone();
        }
        return payload;
    }
    if context["reason"] == "assurance_evaluation_refused" {
        let mut payload = ownership_error_json(detail, context, args);
        payload["exit_code"] = serde_json::json!(exit_code);
        payload["refusal"] = serde_json::json!({"surface":"assurance","rejected_value":context["value"],"exit_code":exit_code});
        payload["changed"] = context["changed"].clone();
        payload["value"] = context["value"].clone();
        for (key, value) in context["recovery"].as_object().into_iter().flatten() {
            payload["recovery"][key] = value.clone();
        }
        return payload;
    }
    if matches!(command_word(args), Some("context" | "history" | "deps")) {
        return orientation_error_json(detail, context, args, exit_code);
    }
    if args.first().is_some_and(|arg| arg == "search") {
        return search_error_json(detail, context, args, exit_code);
    }
    if args.first().is_some_and(|arg| arg == "item") || missing_item(detail) {
        return collection_error_json(detail, context, args, exit_code);
    }
    if context["flag"] == "--status" {
        return status_error_json(detail, context, args, exit_code);
    }
    let mut payload = ownership_error_json(detail, context, args);
    payload["exit_code"] = serde_json::json!(exit_code);
    payload["refusal"] = if context["code"] == "expect_hash_invalid" {
        serde_json::json!({"surface":"update","rejected_value":context["value"],"exit_code":exit_code})
    } else if matches!(
        context["code"].as_str(),
        Some("item_revision_conflict" | "expected_revision_duplicate")
    ) {
        serde_json::json!({"surface":"update","exit_code":exit_code})
    } else if args.first().is_some_and(|command| command == "close")
        || context["code"] == "close_validation_missing_fields"
    {
        close_error_refusal(detail, &payload, exit_code)
    } else {
        command_refusal_detail(detail, args, exit_code)
    };
    payload
}

/// Renders the published `TypeError` envelope without adding command-recovery metadata.
fn unhandled_error_json(detail: &str, exit_code: u8) -> serde_json::Value {
    serde_json::json!({"code":"unknown_error","required":"Inspect command input and runtime state, then retry.","exit_code":exit_code,"type":"urn:pm-cli:error:unknown_error","title":"Unhandled error","detail":detail,"why":"Unexpected runtime failures can occur from environment or extension-level issues.","examples":["pm --help","pm health --json"],"refusal":{"surface":"command","exit_code":exit_code}})
}

/// Preserves published context aliases and the dependency namespace in recovery arguments.
fn orientation_arguments(args: &[String]) -> Vec<String> {
    let command = command_word(args);
    let (context, deps) = (command == Some("context"), command == Some("deps"));
    let index = Invocation::parse(args).command.unwrap_or_default();
    let mut args = args.to_vec();
    if context {
        for arg in &mut args {
            if arg == "--token_budget" || arg.starts_with("--token_budget=") {
                *arg = arg.replacen("--token_budget", "--token-budget", 1);
            } else if arg == "--max-items" || arg.starts_with("--max-items=") {
                *arg = arg.replacen("--max-items", "--limit", 1);
            }
        }
    }
    if deps {
        args.insert(index, "item".to_owned());
    }
    args
}

/// Finds the command behind any leading global switches.
fn command_word(args: &[String]) -> Option<&str> {
    Invocation::parse(args)
        .command
        .map(|index| args[index].as_str())
}

/// Matches orientation command failures to the published problem envelope.
#[allow(clippy::too_many_lines)]
fn orientation_error_json(
    detail: &str,
    context: &serde_json::Value,
    args: &[String],
    exit_code: u8,
) -> serde_json::Value {
    let args = orientation_arguments(args);
    let command = &command_word(&args).unwrap_or_default().to_owned();
    let mut context = context.clone();
    let missing_verification = detail.starts_with("--strict-exit requires --verify");
    if missing_verification {
        context["code"] = serde_json::json!("invalid_argument_value");
    }

    if context["code"] == "invalid_argument_value" {
        for (key, value) in [
            (
                "required",
                serde_json::json!("Use values that match documented command constraints."),
            ),
            ("title", serde_json::json!("Invalid argument value")),
            (
                "next_steps",
                serde_json::json!([
                    "Check allowed values in command help, then rerun with corrected input."
                ]),
            ),
            (
                "examples",
                serde_json::json!([
                    pm_rust::render_pm_command([command.as_str(), "--help"]),
                    "pm contracts --command <command> --flags-only --json"
                ]),
            ),
        ] {
            if context.get(key).is_none() {
                context[key] = value;
            }
        }
    }
    if detail == "History --format must be one of json|toon" {
        context["next_steps"] = serde_json::json!([
            "Allowed values: json|toon",
            "Run \"pm history --help\" to confirm command-specific constraints."
        ]);
    }
    let mut result = ownership_error_json(detail, &context, &args);
    if command != "history" {
        let mut normalized = Vec::new();
        for arg in args.iter().filter(|arg| arg.starts_with("--")) {
            let flag = arg.split_once('=').map_or(arg.as_str(), |(flag, _)| flag);
            if !normalized.contains(&flag) {
                normalized.push(flag);
            }
        }
        result["recovery"]["provided_fields"] = serde_json::json!(normalized);
    }
    if context["code"] == "item_not_found" {
        result["required"] =
            serde_json::json!("Use an existing item ID from current tracker data.");
        result["title"] = serde_json::json!("Item ID not found");
        result["why"] = serde_json::json!("Mutation and read commands operate only on known IDs.");
        result["examples"] = serde_json::json!([
            "pm list --status open --limit 20",
            "pm search \"<keyword>\" --limit 10"
        ]);
        result["next_steps"] = serde_json::json!([
            "Confirm the active --path/PM_PATH scope, then retry with a valid id."
        ]);
        result["refusal"] = serde_json::json!({"surface":"id","rejected_value":context["id"],"exit_code":exit_code});
        result["flag"] = serde_json::json!("id");
        result["value"] = context["id"].clone();
    } else if let Some(surface) = context.get("surface") {
        result["refusal"] = serde_json::json!({"surface":surface,"exit_code":exit_code});
    } else {
        let expanded: Vec<_> = args
            .iter()
            .flat_map(|arg| {
                if command != "history"
                    && arg.starts_with("--")
                    && let Some((flag, value)) = arg.split_once('=')
                {
                    vec![flag.to_owned(), value.to_owned()]
                } else {
                    vec![arg.clone()]
                }
            })
            .collect();
        result["refusal"] = command_refusal_detail(detail, &expanded, exit_code);
    }
    if detail == "History --format must be one of json|toon" {
        let domain = serde_json::json!(["json", "toon"]);
        result["recovery"]["allowed_values"] = domain.clone();
        result["refusal"] =
            serde_json::json!({"surface":"history","legal_domain":domain,"exit_code":exit_code});
    } else if command == "history"
        && context["code"] == "invalid_argument_value"
        && let Some((control, value)) = detail
            .split_whitespace()
            .next()
            .filter(|name| matches!(*name, "--limit" | "--order"))
            .and_then(|control| {
                let invocation = Invocation::parse(&args);
                let mut options = invocation.options.iter();
                let option = options.find(|option| option.name == &control[2..]);
                option
                    .and_then(|option| option.value)
                    .map(|value| (control, value))
            })
    {
        result["refusal"] =
            serde_json::json!({"surface":control,"rejected_value":value,"exit_code":exit_code});
    }
    if let Some(domain) = context["recovery"].get("allowed_values") {
        result["recovery"]["allowed_values"] = domain.clone();
        // Published section diagnostics identify the first supplied operand,
        // even when a later occurrence produced the invalid section.
        let value = Invocation::parse(&args)
            .options
            .into_iter()
            .find(|option| option.name == "section")
            .and_then(|option| {
                option
                    .value
                    .or_else(|| args.get(option.start + 1).map(String::as_str))
            });
        result["refusal"] = serde_json::json!({"surface":"--section","rejected_value":value,"legal_domain":domain,"exit_code":exit_code});
    }
    if let Some(flag) = context.get("flag") {
        result["refusal"] = serde_json::json!({"surface":flag,"rejected_value":context["value"],"exit_code":exit_code});
    }
    if missing_verification {
        let mut missing = vec!["--verify"];
        if !Invocation::parse(&args)
            .options
            .iter()
            .any(|option| args[option.start] == "--strict-exit")
        {
            missing.insert(0, "--strict-exit");
            result["refusal"] =
                serde_json::json!({"surface":"--strict-exit","exit_code":exit_code});
        }
        let mut retry = args.clone();
        retry.push(missing[0].to_owned());
        result["recovery"]["missing"] = serde_json::json!(missing);
        set_recovery_command(&mut result["recovery"], "suggested_retry", &retry);
    }
    if !json_requested(&args)
        && let Some(why) = context.get("why")
    {
        result["why"] = why.clone();
    }
    result["exit_code"] = serde_json::json!(exit_code);
    // Insertion order is part of the wire contract.
    let mut ordered = serde_json::Map::new();
    for key in [
        "code",
        "required",
        "recovery",
        "next_steps",
        "exit_code",
        "type",
        "title",
        "detail",
        "why",
        "examples",
        "refusal",
        "flag",
        "value",
    ] {
        if let Some(value) = result.get(key) {
            ordered.insert(key.to_owned(), value.clone());
        }
    }
    serde_json::Value::Object(ordered)
}

/// Preserves keyword-search usage classification and closed-domain recovery.
fn search_error_json(
    detail: &str,
    context: &serde_json::Value,
    args: &[String],
    exit_code: u8,
) -> serde_json::Value {
    let mut context = context.clone();
    if context.get("code").is_none()
        && (detail.starts_with("Invalid ")
            || detail.contains(" must be ")
            || detail.contains(" requires "))
    {
        context = serde_json::json!({"code":"invalid_argument_value"});
    }
    if context["code"] == "invalid_argument_value" {
        context["required"] =
            serde_json::json!("Use values that match documented command constraints.");
        context["title"] = serde_json::json!("Invalid argument value");
        if context.get("next_steps").is_none() {
            context["next_steps"] = serde_json::json!([
                "Check allowed values in command help, then rerun with corrected input."
            ]);
            context["examples"] = serde_json::json!([
                "pm search --help",
                "pm contracts --command <command> --flags-only --json"
            ]);
        }
    }
    let mut result = ownership_error_json(detail, &context, args);
    result["recovery"]["normalized_args"] = serde_json::json!(args);
    result["exit_code"] = serde_json::json!(exit_code);
    result["refusal"] = command_refusal_detail(detail, args, exit_code);
    if detail.starts_with("--output-budget ") || detail.starts_with("--output-limit ") {
        result["refusal"] = serde_json::json!({"surface":"search","exit_code":exit_code});
    }
    if let Some(recovery) = context["recovery"].as_object() {
        for (key, value) in recovery {
            result["recovery"][key] = value.clone();
        }
    }
    if let Some(domain) = context["recovery"].get("allowed_values") {
        let rejected = args.iter().enumerate().find_map(|(index, arg)| {
            arg.strip_prefix("--type=").or_else(|| {
                (arg == "--type")
                    .then(|| args.get(index + 1).map(String::as_str))
                    .flatten()
            })
        });
        result["refusal"] = serde_json::json!({"surface":"--type","rejected_value":rejected,"legal_domain":domain,"exit_code":exit_code});
        let provided = result["recovery"]["provided_fields"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .map(|flag| flag.split('=').next().unwrap_or_default())
            .collect::<Vec<_>>();
        result["recovery"]["provided_fields"] = serde_json::json!(provided);
    }
    instantiate_search_examples(&mut result, args);
    result
}

/// Projects the refusal of a status that the tracker does not have. Its first example is the
/// same command with an allowed status.
fn status_error_json(
    detail: &str,
    context: &serde_json::Value,
    args: &[String],
    exit_code: u8,
) -> serde_json::Value {
    let domain = &context["recovery"]["allowed_values"];
    let allowed = domain[0].as_str().unwrap_or_default();
    let mut corrected = args.to_vec();
    let value = args
        .iter()
        .position(|arg| arg == "--status")
        .map(|at| at + 1);
    for (index, arg) in corrected.iter_mut().enumerate() {
        if Some(index) == value {
            allowed.clone_into(arg);
        } else if arg.starts_with("--status=") {
            *arg = format!("--status={allowed}");
        }
    }
    let mut payload = ownership_error_json(detail, context, args);
    payload["recovery"]["allowed_values"] = domain.clone();
    payload["next_steps"] = context["next_steps"].clone();
    payload["examples"] =
        serde_json::json!([pm_rust::render_pm_command(&corrected), "pm update --help"]);
    payload["exit_code"] = serde_json::json!(exit_code);
    payload["refusal"] = serde_json::json!({"surface":context["flag"],"rejected_value":context["value"],"legal_domain":domain,"exit_code":exit_code});
    for key in ["flag", "value"] {
        payload[key] = context[key].clone();
    }
    payload
}

/// Instantiates only the fixed SDK template token, never text inside rendered user arguments.
fn instantiate_search_examples(result: &mut serde_json::Value, args: &[String]) {
    let Ok(Cli {
        command: Command::Search { query, .. },
        ..
    }) = Cli::try_parse_from(std::iter::once("pm-rust".to_owned()).chain(args.iter().cloned()))
    else {
        return;
    };
    for example in result["examples"].as_array_mut().into_iter().flatten() {
        let Some(suffix) = example
            .as_str()
            .and_then(|text| text.strip_prefix("pm search <query> "))
        else {
            continue;
        };
        let Some(tail) = pm_rust::parse_command_args(suffix) else {
            *example = serde_json::json!(
                "Search advice could not be decoded safely; inspect command help before retrying."
            );
            continue;
        };
        let mut invocation = vec!["search".to_owned(), query.join(" ")];
        invocation.extend(tail);
        *example = serde_json::json!(
            render_recovery(&invocation).unwrap_or_else(|| "pm search --help".to_owned())
        );
    }
}

/// Removes native clock and discovery controls from published error recovery arguments.
///
/// The lossy projection is for diagnostics. Recovery is published only after
/// checking the original OS arguments in `complete_scoped_refusal`.
fn published_read_arguments<I, S>(args: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let raw = args
        .into_iter()
        .map(|arg| arg.as_ref().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let parsed = Invocation::parse(&raw);
    let mut excluded = vec![false; raw.len()];
    for option in &parsed.options {
        if option.name == "timestamp" || (option.bootstrap && option.name == "workspace") {
            excluded[option.start..option.end].fill(true);
        }
    }
    let mut arguments = raw
        .iter()
        .enumerate()
        .filter(|(index, _)| !excluded[*index])
        .map(|(_, argument)| argument.clone())
        .collect::<Vec<_>>();
    if arguments.starts_with(&["item".to_owned(), "deps".to_owned()]) {
        arguments.remove(0);
    }
    if arguments.first().is_some_and(|command| command == "close") {
        let aliases = Invocation::parse(&arguments)
            .options
            .iter()
            .filter_map(|option| match arguments[option.start].as_str() {
                "--expected" => Some((option.start, "--expected-result")),
                "--actual" => Some((option.start, "--actual-result")),
                _ => None,
            })
            .collect::<Vec<_>>();
        for (index, alias) in aliases {
            alias.clone_into(&mut arguments[index]);
        }
    }
    if arguments
        .first()
        .is_some_and(|command| matches!(command.as_str(), "files" | "docs" | "test"))
    {
        arguments.insert(0, "item".to_owned());
    }
    arguments
}

/// Applies the oracle's item namespace and error classification to collection refusals.
fn collection_error_json(
    detail: &str,
    context: &serde_json::Value,
    args: &[String],
    exit_code: u8,
) -> serde_json::Value {
    let mut context = context.clone();
    if context.get("code").is_none()
        && exit_code == 2
        && (detail.starts_with("Invalid ")
            || detail.contains(" must be ")
            || detail.contains(" requires "))
    {
        context = serde_json::json!({"code":"invalid_argument_value","required":"Use values that match documented command constraints.","next_steps":["Check allowed values in command help, then rerun with corrected input."],"title":"Invalid argument value","examples":["pm item --help","pm contracts --command <command> --flags-only --json"]});
    }
    let missing = missing_item(detail);
    if missing {
        let steps = context.get("next_steps").cloned().unwrap_or_else(|| {
            serde_json::json!([
                "Confirm the active --path/PM_PATH scope, then retry with a valid id."
            ])
        });
        context = serde_json::json!({"code":"item_not_found","required":"Use an existing item ID from current tracker data.","next_steps":steps,"title":"Item ID not found","why":"Mutation and read commands operate only on known IDs.","examples":["pm list --status open --limit 20","pm search \"<keyword>\" --limit 10"]});
    }
    let mut result = ownership_error_json(detail, &context, args);
    if let Some(recovery) = context["recovery"].as_object() {
        for (key, value) in recovery {
            result["recovery"][key] = value.clone();
        }
    }
    result["exit_code"] = serde_json::json!(exit_code);
    result["refusal"] = command_refusal_detail(detail, &args[1..], exit_code);
    if missing {
        let id = &detail["Item ".len()..detail.len() - " not found".len()];
        result["refusal"] =
            serde_json::json!({"surface":"id","rejected_value":id,"exit_code":exit_code});
        result["flag"] = serde_json::json!("id");
        result["value"] = serde_json::json!(id);
    }
    if let Some(flag) = context["flag"]
        .as_str()
        .filter(|_| context["code"] == "unknown_option")
    {
        result.as_object_mut().map(|map| map.shift_remove("why"));
        result["refusal"] =
            serde_json::json!({"surface":flag,"rejected_value":flag,"exit_code":exit_code});
    }
    result
}

/// Captures the real invocation lossily so malformed OS strings cannot panic in diagnostics.
fn raw_invocation() -> Vec<String> {
    std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

/// Resolves an explicit native workspace into canonical published bootstrap tokens.
fn invocation_scope(raw: &[String]) -> Vec<String> {
    Invocation::parse(raw)
        .scope()
        .map_or_else(Vec::new, pm_rust::pm_path_args)
}

/// Removes only bootstrap scope options while retaining every command value verbatim.
fn strip_bootstrap_scope(args: &mut Vec<String>) {
    let ranges = Invocation::parse(args)
        .options
        .iter()
        .filter(|option| option.bootstrap && option.name == "workspace")
        .map(|option| option.start..option.end)
        .collect::<Vec<_>>();
    for range in ranges.into_iter().rev() {
        args.drain(range);
    }
}

/// Renders recovery arguments with the binary that supports them.
fn render_recovery(args: &[String]) -> Option<String> {
    pm_rust::replay_command(recovery_binary(args), args)
}

/// Chooses the executable that understands the recorded arguments.
fn recovery_binary(args: &[String]) -> &'static str {
    let invocation = Invocation::parse(args);
    let native = invocation.options.iter().any(|option| match option.name {
        "artifact-cwd" => true,
        "append-stable" => invocation
            .command
            .and_then(|index| args.get(index + usize::from(args[index] == "item")))
            .is_some_and(|command| command == "docs"),
        _ => false,
    });
    if native { "pm-rust" } else { "pm" }
}

/// Replace a command after scope changes without leaving a stale or lossy string.
fn set_recovery_command(target: &mut serde_json::Value, key: &str, args: &[String]) {
    if let Some(command) = render_recovery(args) {
        target[key] = command.into();
    } else {
        target
            .as_object_mut()
            .and_then(|fields| fields.shift_remove(key));
    }
}

/// Keep unrelated text and explicit producer scopes intact. Only prose steps
/// can display the diagnostic returned when a new command cannot be rendered.
fn scoped_replay(command: &str, scope: &[String]) -> Result<Option<String>, String> {
    if !command.starts_with("pm ") {
        return Ok(None);
    }
    let mut args = pm_rust::parse_recovery_command(command).ok_or_else(|| {
        "Recovery advice could not be decoded safely; inspect command help before retrying."
            .to_owned()
    })?;
    args.remove(0);
    let already_scoped = Invocation::parse(&args).scope().is_some();
    if !already_scoped {
        args.splice(0..0, scope.iter().cloned());
    }
    let rendered = render_recovery(&args).ok_or_else(|| {
        let invocation = Invocation::parse(&args);
        format!(
            "Run {} on the same tracker using the original operands.",
            recovery_operation(&args, &invocation)
        )
    })?;
    Ok((!already_scoped).then_some(rendered))
}

/// Replace unreplayable steps with manual guidance.
fn scope_recovery_command(command: &str, scope: &[String]) -> Option<String> {
    scoped_replay(command, scope).unwrap_or_else(Some)
}

/// Update a command in place, or signal that the enclosing field must be omitted.
fn retain_scoped_command(value: &mut serde_json::Value, scope: &[String]) -> bool {
    let command = value.as_str().unwrap_or_default();
    match scoped_replay(command, scope) {
        Ok(Some(scoped)) => *value = scoped.into(),
        Ok(None) => {}
        Err(_) => return false,
    }
    true
}

/// Preserves explicit tracker scope for every recovery bundle, including close evidence.
fn preserve_refusal_scope(payload: &mut serde_json::Value, raw: &[String]) {
    let scope = invocation_scope(raw);
    if scope.is_empty() {
        return;
    }
    if let Some(steps) = payload
        .get_mut("next_steps")
        .and_then(serde_json::Value::as_array_mut)
    {
        for step in steps {
            if let Some(scoped) = step
                .as_str()
                .and_then(|text| scope_recovery_command(text, &scope))
            {
                *step = serde_json::json!(scoped);
            }
        }
    }
    let duplicate = matches!(
        payload["code"].as_str(),
        Some("duplicate_target_missing" | "duplicate_target_is_duplicate")
    );
    if let Some(examples) = payload
        .get_mut("examples")
        .and_then(serde_json::Value::as_array_mut)
        && duplicate
    {
        examples.retain_mut(|example| retain_scoped_command(example, &scope));
    }
    let close_evidence = payload["code"] == "close_validation_missing_fields";
    let lock_conflict = payload["code"] == "lock_conflict";
    let Some(recovery) = payload
        .get_mut("recovery")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return;
    };
    for (args_key, command_key) in [
        ("normalized_args", "attempted_command"),
        ("suggested_retry_args", "suggested_retry"),
    ] {
        let Some(values) = recovery.get(args_key).and_then(serde_json::Value::as_array) else {
            if let Some(command) = recovery.get_mut(command_key)
                && !retain_scoped_command(command, &scope)
            {
                recovery.shift_remove(command_key);
            }
            continue;
        };
        let mut args = values
            .iter()
            .filter_map(serde_json::Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if Invocation::parse(&args).scope().is_none() {
            args.splice(0..0, scope.clone());
        }
        let rendered = if command_key == "attempted_command" {
            Some(pm_rust::record_attempted_command(
                recovery_binary(&args),
                &args,
            ))
        } else {
            render_recovery(&args)
        };
        if let Some(command) = rendered {
            recovery.insert(command_key.to_owned(), command.into());
        } else {
            recovery.shift_remove(command_key);
        }
        recovery.insert(args_key.to_owned(), serde_json::json!(args));
    }
    if recovery
        .get("normalized_args")
        .is_some_and(serde_json::Value::is_array)
    {
        let mut fields = recovery
            .get("provided_fields")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default();
        fields.retain(|flag| flag != "--pm-path");
        fields.insert(0, serde_json::json!("--pm-path"));
        recovery.insert("provided_fields".to_owned(), serde_json::json!(fields));
    }
    if close_evidence
        && recovery
            .get_mut("next_best_command")
            .is_some_and(|command| !retain_scoped_command(command, &scope))
    {
        recovery.shift_remove("next_best_command");
    }
    if lock_conflict && recovery.contains_key("suggested_retry_args") {
        // The original example was built before bootstrap scope was restored.
        payload["examples"] = serde_json::Value::Array(
            recovery
                .get("suggested_retry")
                .cloned()
                .into_iter()
                .collect(),
        );
    }
}

/// Formats the published machine-readable refusal for a rejected list cursor.
fn cursor_error_json(code: &str, detail: &str, args: &[String]) -> serde_json::Value {
    let mut provided = Vec::new();
    for arg in args {
        let flag = arg.split('=').next().unwrap_or_default().to_owned();
        if flag.starts_with("--") && !provided.contains(&flag) {
            provided.push(flag);
        }
    }
    let recovery_args = orientation_arguments(args);
    let mut recovery = serde_json::json!({});
    recovery["attempted_command"] =
        pm_rust::record_attempted_command(recovery_binary(&recovery_args), &recovery_args).into();
    recovery["normalized_args"] = recovery_args.into();
    recovery["provided_fields"] = provided.into();
    let mut payload = serde_json::json!({"code":code,"required":"Adjust command input or tracker state and retry.","recovery":recovery});
    if code == "invalid_query_cursor" {
        let flag = if args
            .iter()
            .any(|arg| arg == "--cursor" || arg.starts_with("--cursor="))
        {
            "--cursor"
        } else {
            "--after"
        };
        payload["next_steps"] = serde_json::json!([format!(
            "Repeat the original query without {flag} to obtain a fresh cursor."
        )]);
    }
    for (key, value) in [
        ("exit_code", serde_json::json!(2)),
        (
            "type",
            serde_json::json!(format!("urn:pm-cli:error:{code}")),
        ),
        ("title", serde_json::json!(detail)),
        ("detail", serde_json::json!(detail)),
        (
            "why",
            serde_json::json!(
                "pm enforces explicit, deterministic contracts for data and command semantics."
            ),
        ),
        (
            "examples",
            serde_json::json!(["pm --help", "pm <command> --help"]),
        ),
        (
            "refusal",
            serde_json::json!({"surface":args.first().filter(|command| matches!(command.as_str(),"context"|"deps"|"search"|"assurance")).map_or("list",String::as_str),"exit_code":2}),
        ),
    ] {
        payload[key] = value;
    }
    payload
}

/// Formats a published ownership conflict and command recovery receipt.
fn ownership_error_json(
    detail: &str,
    context: &serde_json::Value,
    args: &[String],
) -> serde_json::Value {
    let mut recovery_args = args.to_vec();
    if (matches!(
        context["code"].as_str(),
        Some("lock_conflict" | "item_not_found")
    ) || unusable_tracker(context))
        && args.first().is_some_and(|arg| arg == "comment")
    {
        "comments".clone_into(&mut recovery_args[0]);
        recovery_args.insert(0, "item".to_owned());
    }
    let mut payload = cursor_error_json(
        context["code"].as_str().unwrap_or("command_failed"),
        detail,
        &recovery_args,
    );
    apply_ownership_guidance(&mut payload, context);
    for key in ["required", "examples", "next_steps", "title"] {
        if let Some(value) = context.get(key) {
            payload[key] = value.clone();
        }
    }
    let include_why = context["code"].as_str().is_some_and(|code| {
        !matches!(
            code,
            "unknown_command"
                | "unknown_option"
                | "missing_required_option"
                | "missing_required_argument"
                | "invalid_argument_value"
                | "invalid_command_usage"
                | "command_failed"
        )
    });
    if include_why && let Some(why) = context.get("why") {
        payload["why"] = why.clone();
    }
    apply_close_error_recovery(&mut payload, context, args);
    let mut ordered = serde_json::Map::new();
    for key in [
        "code",
        "required",
        "recovery",
        "next_steps",
        "exit_code",
        "type",
        "title",
        "detail",
        "why",
        "examples",
        "refusal",
    ] {
        if key == "why" && !include_why {
            continue;
        }
        if let Some(value) = payload.get(key) {
            ordered.insert(key.to_owned(), value.clone());
        }
    }
    payload = serde_json::Value::Object(ordered);
    payload["exit_code"] = serde_json::json!(4);
    payload["refusal"] = command_refusal_detail(
        detail,
        if args.first().is_some_and(|s| s == "item") {
            &args[1..]
        } else {
            args
        },
        4,
    );
    for key in [
        "flag",
        "value",
        "claimed_by",
        "claimed_at",
        "claim_source",
        "claim_activity",
    ] {
        if let Some(value) = context.get(key) {
            payload[key] = value.clone();
        }
    }
    if context["code"] == "item_revision_conflict" {
        for key in ["expected_revision", "current_revision", "item_id"] {
            payload[key] = context[key].clone();
        }
    }
    if context.get("claimed_by").is_some() {
        payload["item_id"] = context["item_id"].clone();
    }
    if let Some(details) = context.get("details") {
        payload["details"] = details.clone();
    }
    payload
}

/// Applies code-specific ownership and lock guidance at the common envelope boundary.
fn apply_ownership_guidance(payload: &mut serde_json::Value, context: &serde_json::Value) {
    match context["code"].as_str() {
        Some("ownership_conflict") => {
            payload["title"] = serde_json::json!("Ownership conflict");
            payload["required"] = serde_json::json!(
                "Run as the assigned owner, claim the item when appropriate, or use --force only for an approved override."
            );
            payload["next_steps"] = serde_json::json!([
                "Use --force for approved systematic metadata updates performed by leads or maintainers.",
                "Use --force when correcting known stale metadata after coordinating ownership changes.",
                "For non-terminal reassignment, prefer \"pm claim <ID>\" before running other mutations."
            ]);
            payload["examples"] = serde_json::json!([
                "pm claim pm-a1b2",
                "pm update pm-a1b2 --status in_progress --force"
            ]);
            payload["why"] = serde_json::json!(
                "Ownership checks prevent accidental concurrent mutations on claimed items and protect against conflicting writes."
            );
        }
        Some("lock_conflict") => {
            payload["title"] = serde_json::json!("Lock conflict");
            payload["required"] = serde_json::json!(
                "Wait for lock release, then retry the same operation. Set PM_LOCK_WAIT_MS to a larger bounded millisecond budget for expected contention."
            );
            payload["why"] =
                serde_json::json!("Locking protects item files from concurrent write races.");
            if context["completed_step"] == "claim" {
                payload["examples"] = serde_json::json!(["pm update --help"]);
                payload["recovery"]["completed_step"] = context["completed_step"].clone();
                payload["recovery"]["retry_after_ms"] =
                    context["recovery"]["retry_after_ms"].clone();
                return;
            }
            if matches!(context["completed_step"].as_str(), Some("close" | "update")) {
                payload["examples"] = serde_json::json!(["pm release --help"]);
                if context["completed_step"] == "update" {
                    payload["recovery"]["completed_step"] = context["completed_step"].clone();
                    payload["recovery"]["retry_after_ms"] =
                        context["recovery"]["retry_after_ms"].clone();
                }
                return;
            }
            if let Some(retry) = render_recovery(&recovery_arguments(payload)) {
                payload["examples"] = serde_json::json!([retry]);
                payload["recovery"]["suggested_retry"] = retry.into();
            }
            payload["recovery"]["suggested_retry_args"] =
                payload["recovery"]["normalized_args"].clone();
        }
        None => {
            payload["title"] = serde_json::json!("Command failed");
        }
        _ => {}
    }
}

/// Mirrors the published withdrawal when delimited command data resembles a missing evidence flag.
fn close_retry_unambiguous(args: &[String], missing: &[String]) -> bool {
    !args.iter().any(|arg| arg == "--")
        || args.iter().skip(1).all(|arg| {
            let flag = match arg.split('=').next().unwrap_or_default() {
                "--expected" | "--expected_result" => "--expected-result",
                "--actual" | "--actual_result" => "--actual-result",
                flag => flag,
            };
            !missing.iter().any(|missing| missing == flag)
        })
}

/// Adds actionable close evidence recovery at the shared refusal boundary.
fn apply_close_error_recovery(
    payload: &mut serde_json::Value,
    context: &serde_json::Value,
    args: &[String],
) {
    if uninitialized_tracker(context) {
        return;
    }
    // An update to the close status is refused like a closure, and repeats as the whole update.
    let closing_update = args.first().is_some_and(|command| command == "update")
        && (unfinished_close_refusal(context)
            || context["code"] == "close_validation_missing_fields");
    if (closing_update || args.first().is_some_and(|command| command == "close"))
        && let Some(recovery) = context["recovery"].as_object()
    {
        for (key, value) in recovery {
            payload["recovery"][key] = value.clone();
        }
    }
    if context["code"] == "close_validation_missing_fields" {
        payload["title"] = serde_json::json!("Close is missing required evidence");
    }
    if args.first().is_some_and(|command| command == "close") {
        if let Some(values) = payload["recovery"]["suggested_retry_args"].as_array() {
            let mut retry = values
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>();
            strip_bootstrap_scope(&mut retry);
            set_recovery_command(&mut payload["recovery"], "suggested_retry", &retry);
            payload["recovery"]["suggested_retry_args"] = serde_json::json!(retry);
        }
        if context["code"] == "close_validation_missing_fields" {
            let missing = payload["recovery"]["missing"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>();
            let mut retry = args.to_vec();
            let insertion = if retry.iter().any(|arg| arg == "--") {
                1
            } else {
                retry.len()
            };
            retry.splice(
                insertion..insertion,
                missing
                    .iter()
                    .flat_map(|flag| [flag.clone(), "<value>".to_owned()]),
            );
            let target = context["recovery"]["suggested_retry_args"]
                .as_array()
                .and_then(|values| {
                    values
                        .windows(2)
                        .find(|pair| pair[0] == "update")
                        .and_then(|pair| pair[1].as_str())
                })
                .or_else(|| args.get(1).map(String::as_str))
                .unwrap_or_default();
            let mut update = vec!["update".to_owned(), target.to_owned()];
            for flag in &missing {
                update.extend([flag.clone(), "<value>".to_owned()]);
            }
            let mut recovery = serde_json::json!({});
            for key in [
                "attempted_command",
                "normalized_args",
                "provided_fields",
                "missing",
            ] {
                if let Some(value) = payload["recovery"].get(key) {
                    recovery[key] = value.clone();
                }
            }
            if close_retry_unambiguous(args, &missing) {
                set_recovery_command(&mut recovery, "suggested_retry", &retry);
                recovery["suggested_retry_args"] = serde_json::json!(retry);
            }
            set_recovery_command(&mut recovery, "next_best_command", &update);
            payload["recovery"] = recovery;
            payload["required"] = serde_json::json!(format!(
                "Supply {}: pm close accepts them and records them in the same write as the closure.",
                missing.join(", ")
            ));
            payload["next_steps"] = serde_json::json!([
                "Run recovery.suggested_retry when it is present: the same close with the missing flags added, so one write records the evidence and the closure.",
                "Without it, record the evidence with recovery.next_best_command, then repeat the original close.",
                "Use --validate-close warn only when governance permits an evidenced exception."
            ]);
        }
    }
}

/// Formats command-specific rejected flag values in usage refusals.
fn command_refusal_detail(detail: &str, args: &[String], exit_code: u8) -> serde_json::Value {
    let parsed = Invocation::parse(args);
    let surface = detail
        .split_whitespace()
        .filter(|word| word.starts_with("--"))
        .map(|word| word.trim_end_matches([',', '.']))
        .find(|word| args.iter().any(|arg| arg == word));
    if let Some(surface) = surface {
        if detail.contains("not both") {
            return serde_json::json!({"surface":surface,"exit_code":exit_code});
        }
        let rejected = args
            .iter()
            .position(|arg| arg == surface)
            .and_then(|index| {
                args.get(index + 1)
                    .filter(|_| !parsed.is_identity_or_format(index + 1))
            });
        if let Some(rejected) = rejected {
            return serde_json::json!({"surface":surface,"rejected_value":rejected,"exit_code":exit_code});
        }
        return serde_json::json!({"surface":surface,"exit_code":exit_code});
    }
    let surface = parsed.command.map_or(&args[0], |index| &args[index]);
    serde_json::json!({"surface":surface,"exit_code":exit_code})
}

/// Extracts closure refusal flags from prose and recovery evidence in oracle order.
fn close_error_refusal(
    detail: &str,
    payload: &serde_json::Value,
    exit_code: u8,
) -> serde_json::Value {
    let args = recovery_arguments(payload);
    let parsed = Invocation::parse(&args);
    let flag = payload["flag"].as_str().or_else(|| {
        detail
            .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '-' && ch != '_')
            .filter(|word| word.starts_with("--"))
            .find(|word| args.iter().any(|arg| arg == word))
    });
    let surface = flag
        .or_else(|| payload["recovery"]["missing"][0].as_str())
        .unwrap_or("close");
    let mut receipt = serde_json::json!({"surface":surface});
    if let Some(flag) = flag {
        let rejected = args.iter().position(|arg| *arg == flag).and_then(|index| {
            args.get(index + 1)
                .filter(|_| !parsed.is_identity_or_format(index + 1))
        });
        if let Some(rejected) = rejected {
            receipt["rejected_value"] = serde_json::json!(rejected);
        }
    }
    receipt["exit_code"] = serde_json::json!(exit_code);
    receipt
}

/// Writes list output in the same encoding used for its budget measurement.
fn write_list_to(
    writer: &mut dyn Write,
    result: &pm_rust::ListOutput,
    json: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    if json {
        result.write_read_json(writer)?;
        writer.write_all(b"\n")?;
        writer.flush()?;
        return Ok(());
    }
    writer.write_all(pm_rust::stringify_toon(result)?.as_bytes())?;
    writer.flush()?;
    Ok(())
}

/// Selects the current context/dependency diagnostic contract without changing other commands.
fn current_orientation_refusal(payload: &serde_json::Value) -> bool {
    if payload["recovery"]["token_budget"].is_object() {
        return true;
    }
    let args = recovery_arguments(payload);
    Invocation::parse(&args).command.is_some_and(|index| {
        matches!(args[index].as_str(), "context" | "deps")
            || (args[index] == "item" && args.get(index + 1).is_some_and(|arg| arg == "deps"))
    })
}

/// Shared current diagnostics omit a detail that duplicates the title.
fn duplicate_refusal_detail(payload: &serde_json::Value) -> bool {
    payload["detail"] == payload["title"]
}

/// Preserves line breaks while replacing control characters in current diagnostic text.
fn orientation_diagnostic_text(
    payload: &serde_json::Value,
    text: String,
    orientation: bool,
) -> String {
    if !orientation {
        return text;
    }
    let recovery = &payload["recovery"];
    let commands = ["suggested_retry", "next_best_command"]
        .into_iter()
        .filter_map(|key| recovery[key].as_str())
        .chain(
            recovery["fallback_candidates"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|candidate| candidate["command"].as_str()),
        )
        .chain(
            payload["examples"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str),
        );
    let mut spans = Vec::new();
    for command in commands.filter(|command| command.starts_with("pm ")) {
        let Some(args) = pm_rust::parse_command_args(command) else {
            continue;
        };
        let Some(scope) = Invocation::parse(&args[1..]).scope() else {
            continue;
        };
        let quoted = pm_rust::quote_command_arg(scope);
        for flag in ["--pm-path", "--path", "--workspace"] {
            for separator in [" ", "="] {
                let prefix = format!("{flag}{separator}");
                let argument = format!("{prefix}{quoted}");
                for (offset, _) in command.match_indices(&argument) {
                    for (start, _) in text.match_indices(command) {
                        let start = start + offset + prefix.len();
                        spans.push(start..start + quoted.len());
                    }
                }
            }
        }
    }
    let mut sanitized = String::with_capacity(text.len());
    for (index, c) in text.char_indices() {
        if spans.iter().any(|span| span.contains(&index)) {
            sanitized.push(c);
            continue;
        }
        push_diagnostic_char(
            &mut sanitized,
            c,
            text.as_bytes().get(index + 1) == Some(&b'\n'),
        );
    }
    sanitized
}

/// Applies the published diagnostic cleanup to one attempted command record.
fn display_attempted_command(record: &str) -> String {
    let mut display = String::with_capacity(record.len());
    let mut chars = record.chars().peekable();
    while let Some(ch) = chars.next() {
        push_diagnostic_char(&mut display, ch, chars.peek() == Some(&'\n'));
    }
    display
}

/// Keeps line breaks, as the published CLI does, and replaces other terminal controls.
fn push_diagnostic_char(output: &mut String, ch: char, before_line_feed: bool) {
    match ch {
        '\r' if before_line_feed => {}
        '\r' => output.push_str(r"\r"),
        '\x1b' => output.push_str(r"\x1b"),
        '\x07' => output.push_str(r"\x07"),
        ch if ch.is_control() && ch != '\n' => output.push(' '),
        ch => output.push(ch),
    }
}

/// Writes readable refusals directly in renderer tests.
#[cfg(test)]
fn write_cursor_refusal_to(
    writer: &mut dyn Write,
    payload: &serde_json::Value,
) -> Result<(), Box<dyn std::error::Error>> {
    write_readable_refusal_to(writer, payload, false, current_orientation_refusal(payload))
}

/// Renders the refusal with closure details selected by the parsed invocation.
#[allow(clippy::too_many_lines)]
fn write_readable_refusal_to(
    writer: &mut dyn Write,
    payload: &serde_json::Value,
    terminal_close: bool,
    orientation: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let attempted = payload["recovery"]["attempted_command"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| {
            payload["recovery"]["normalized_args"].as_array()?;
            let args = recovery_arguments(payload);
            Some(pm_rust::record_attempted_command(
                recovery_binary(&args),
                &args,
            ))
        });
    let close_evidence = payload["code"] == "close_validation_missing_fields";
    let run = payload["recovery"]["suggested_retry"].as_str().filter(|_| close_evidence)
        .map_or_else(String::new, |retry| format!("\nRun: {retry}\nTemplate: replace every placeholder with real evidence before running."));
    let mut parts = vec![format!(
        "Error: {}{run}\n\nWhat is required:\n  {}",
        payload["title"].as_str().unwrap_or_default(),
        payload["required"].as_str().unwrap_or_default()
    )];
    if let Some(steps) = payload["next_steps"].as_array() {
        parts.push("\nNext steps:".to_owned());
        parts.extend(
            steps
                .iter()
                .map(|step| format!("  - {}", step.as_str().unwrap_or_default())),
        );
    }
    if !duplicate_refusal_detail(payload) {
        parts.push(format!(
            "\nWhat happened:\n  {}",
            payload["detail"].as_str().unwrap_or_default()
        ));
    }
    append_claim_holder(&mut parts, payload);
    append_refusal_why(&mut parts, payload);
    if !close_evidence && let Some(examples) = payload["examples"].as_array() {
        parts.push("\nExamples:".to_owned());
        parts.extend(
            examples
                .iter()
                .map(|example| format!("  - {}", example.as_str().unwrap_or_default())),
        );
    }
    append_refusal_details(&mut parts, payload);
    if payload["recovery"]["token_budget"].is_object() {
        append_budget_recovery(&mut parts, &payload["recovery"]);
    } else {
        parts.push("\nRecovery bundle:".to_owned());
        if !close_evidence && let Some(retry) = payload["recovery"]["suggested_retry"].as_str() {
            parts.push(format!("  suggested_retry: {retry}"));
        }
        if let Some(attempted) = attempted {
            parts.push(format!(
                "  attempted_command: {}",
                display_attempted_command(&attempted)
            ));
        }
    }
    if payload["recovery"]["suggested_retry_args"].is_array()
        && payload["recovery"].get("suggested_retry").is_none()
        && !payload["next_steps"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|step| {
                step.as_str()
                    .is_some_and(|text| text.contains("recovery.suggested_retry_args"))
            })
    {
        parts.push(
            "  Use --json for the exact arguments in recovery.suggested_retry_args.".to_owned(),
        );
    }
    if let Some(fields) = payload["recovery"]["provided_fields"]
        .as_array()
        .filter(|fields| !fields.is_empty())
    {
        parts.push(format!(
            "  provided_fields: {}",
            fields
                .iter()
                .filter_map(serde_json::Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if let Some(missing) = payload["recovery"]["missing"].as_array() {
        parts.push(format!(
            "  missing: {}",
            missing
                .iter()
                .filter_map(serde_json::Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if (close_evidence || terminal_close)
        && let Some(command) = payload["recovery"]["next_best_command"].as_str()
    {
        parts.push(format!("  next_best_command: {command}"));
    }

    append_recovery_domains(&mut parts, &payload["recovery"]);
    writer.write_all(
        orientation_diagnostic_text(payload, format!("{}\n", parts.join("\n")), orientation)
            .as_bytes(),
    )?;
    writer.flush()?;
    Ok(())
}

/// Renders the holder and the published stale-policy suffix when available.
fn append_claim_holder(parts: &mut Vec<String>, payload: &serde_json::Value) {
    if let Some(holder) = payload["claimed_by"].as_str() {
        let holder = if holder.chars().count() > 120 {
            format!("{}...", holder.chars().take(120).collect::<String>())
        } else {
            holder.to_owned()
        };
        let since = payload["claimed_at"]
            .as_str()
            .filter(|value| !value.is_empty())
            .map_or_else(String::new, |value| format!(" since {value}"));
        let activity = &payload["claim_activity"];
        let policy = &activity["stale_policy"];
        let setting = policy["setting"].as_str().unwrap_or_default();
        let threshold = &policy["threshold_hours"];
        let hours = activity["idle_hours"].as_i64();
        let idle = if activity["state"] == "unknown" {
            let cause = if activity["history_unreadable"] == true {
                "history unreadable".to_owned()
            } else if let Some(reason) = activity["unproven_activity"].as_str() {
                format!("idleness unproven: {reason}")
            } else {
                "no valid activity time".to_owned()
            };
            let last = hours.map_or_else(String::new, |h| {
                format!(", last recorded activity {h}h ago")
            });
            format!("; activity unknown under {setting}={threshold} ({cause}{last})")
        } else {
            hours.map_or_else(String::new, |hours| {
                let state = if policy["stale"] == true {
                    "stale"
                } else {
                    "active"
                };
                format!("; idle {hours}h, {state} under {setting}={threshold}")
            })
        };
        parts.push(format!(
            "\nHeld by: {holder} ({}{since}){idle}",
            payload["claim_source"].as_str().unwrap_or("unknown")
        ));
    }
}

/// Appends structured refusal details in the published human indentation.
fn append_refusal_details(parts: &mut Vec<String>, payload: &serde_json::Value) {
    if let Some(details) = payload.get("details") {
        parts.push("\nDetails:".to_owned());
        parts.extend(
            pm_rust::stringify_json(details, true)
                .lines()
                .map(|line| format!("  {line}")),
        );
    }
}

/// Appends published human explanations while keeping close-evidence guidance in its recovery hint.
fn append_refusal_why(parts: &mut Vec<String>, payload: &serde_json::Value) {
    if payload["code"] == "close_validation_missing_fields" {
        return;
    }
    if let Some(why) = payload["why"].as_str() {
        parts.push(format!("\nWhy:\n  {why}"));
    } else if payload["recovery"]["token_budget"].is_object() {
        parts.push("\nWhy:\n  Budget advice is verified against the current query. A minimum is reported only after every smaller positive budget is checked.".to_owned());
    } else if payload["code"] == "command_failed" {
        parts.push("\nWhy:\n  pm enforces explicit, deterministic contracts for data and command semantics.".to_owned());
    } else if payload["code"] == "invalid_argument_value" {
        parts.push("\nWhy:\n  Validation protects data consistency and deterministic behavior across commands.".to_owned());
    } else if payload["code"] == "unknown_option" {
        parts.push(
            "\nWhy:\n  Option contracts are command-specific and intentionally validated."
                .to_owned(),
        );
    }
}

/// Bounds human legal-domain examples without changing complete structured evidence.
fn append_recovery_domains(parts: &mut Vec<String>, recovery: &serde_json::Value) {
    for key in [
        "allowed_values",
        "candidate_commands",
        "candidate_commands_total",
        "option_scope",
    ] {
        if let Some(value) = recovery.get(key) {
            let value = value.as_array().map_or_else(
                || {
                    value
                        .as_str()
                        .map_or_else(|| value.to_string(), str::to_owned)
                },
                |values| {
                    values
                        .iter()
                        .take(if key == "allowed_values" && values.len() > 12 {
                            8
                        } else {
                            usize::MAX
                        })
                        .filter_map(serde_json::Value::as_str)
                        .map(|value| {
                            if key != "allowed_values"
                                || !value.is_empty()
                                    && value
                                        .chars()
                                        .all(|ch| ch.is_alphanumeric() || "._:/@=-".contains(ch))
                            {
                                value.to_owned()
                            } else {
                                serde_json::json!(value).to_string()
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                },
            );
            parts.push(format!("  {key}: {value}"));
            if key == "allowed_values"
                && let Some(values) = recovery[key].as_array().filter(|values| values.len() > 12)
            {
                parts.push(format!("  allowed_values_omitted: {} (complete domain via SDK error.context.recovery.allowed_values; JSON diagnostics may be budgeted)",values.len()-8));
            }
        }
    }
}

/// Renders compact, verified packet recovery without inventing attempted-command fields.
fn append_budget_recovery(parts: &mut Vec<String>, recovery: &serde_json::Value) {
    let bounds = &recovery["token_budget"];
    let feasible = bounds["feasible_tokens"]
        .as_u64()
        .map_or_else(|| "unavailable".to_owned(), |value| value.to_string());
    let minimum = bounds["minimum_feasible_tokens"]
        .as_u64()
        .map_or_else(|| "not established".to_owned(), |value| value.to_string());
    parts.push(format!("\nRecovery bundle:\n  requested_token_budget: {}\n  feasible_token_budget: {feasible}\n  minimum_token_budget: {minimum}", bounds["requested_tokens"]));
    // The representable-scope renderer keeps the published empty shell field
    // when an exact retry argv survives. A scope loss removes both.
    if recovery["suggested_retry_args"].is_array() || recovery["suggested_retry"].is_string() {
        parts.push(format!(
            "  suggested_retry: {}",
            recovery["suggested_retry"].as_str().unwrap_or_default()
        ));
    }
    parts.push("  suggested_flags: --token-budget".to_owned());
    if let Some(command) = recovery["next_best_command"].as_str() {
        parts.push(format!("  next_best_command: {command}"));
    }
    parts.push("  fallback_candidates:".to_owned());
    for candidate in recovery["fallback_candidates"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let source = candidate["source"].as_str().unwrap_or_default();
        let reason = candidate["reason"].as_str().unwrap_or_default();
        parts.push(candidate["command"].as_str().map_or_else(
            || format!("    - {source} ({reason})"),
            |command| format!("    - {source}: {command} ({reason})"),
        ));
    }
}

/// Emit the same warning frame before either a successful context packet or its refusal.
fn write_settings_warning_to(
    writer: &mut dyn Write,
    warning: &str,
    json: bool,
) -> std::io::Result<()> {
    if json {
        let payload = serde_json::json!({"type":"warning","warnings":["settings_read_invalid_schema"],"warning_details":[{"code":"settings_read_invalid_schema","message":warning}]});
        writeln!(writer, "{}", pm_rust::stringify_json(&payload, false))
    } else {
        writeln!(writer, "{warning}")
    }
}

/// Preserve warning details inside the published JSON refusal envelope.
fn attach_settings_warning(payload: &mut serde_json::Value, warning: Option<&str>) {
    if let Some(warning) = warning {
        payload["warnings"] = serde_json::json!(["settings_read_invalid_schema"]);
        payload["warning_details"] =
            serde_json::json!([{"code":"settings_read_invalid_schema","message":warning}]);
    }
}

/// Preserve independent settings diagnostics even for unclassified item and I/O errors.
fn write_runtime_error_to(
    writer: &mut dyn Write,
    error: &dyn std::error::Error,
    warning: Option<&str>,
    json: bool,
) -> std::io::Result<()> {
    let detail = refusal::diagnostic(&error.to_string(), &raw_invocation());
    if json && warning.is_some() {
        let mut payload = serde_json::json!({"error":format!("pm-rust: {detail}"),"exit_code":2});
        attach_settings_warning(&mut payload, warning);
        writeln!(writer, "{}", pm_rust::stringify_json(&payload, true))
    } else {
        writeln!(writer, "pm-rust: {detail}")
    }
}

/// Render context through caller-owned streams, including diagnostic write failures.
fn write_context_to(
    writer: &mut dyn Write,
    diagnostics: &mut dyn Write,
    result: &pm_rust::ListOutput,
    json: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(warning) = result.settings_warning() {
        write_settings_warning_to(diagnostics, warning, json)?;
    }
    write_search_to(writer, result, json)?;
    if result["context_intent"]["result_omitted"] == true {
        return Err(Box::new(pm_rust::PmRustError::OutputBudgetExceeded));
    }
    Ok(())
}

/// Counts distinct fields across close and its separately locked release, including intervening claims.
fn close_release_changed_field_count(close_fields: &[String], release_changed: usize) -> usize {
    let mut fields: std::collections::BTreeSet<&str> =
        close_fields.iter().map(String::as_str).collect();
    if release_changed > 0 {
        fields.extend(["assignee", "claim_principal"]);
    }
    fields.len()
}

/// Indexes a serialized comment receipt while retaining errors and older non-object rows.
fn indexed_comment_receipt(
    outcome: Result<serde_json::Value, serde_json::Error>,
) -> Result<serde_json::Value, serde_json::Error> {
    let mut payload = outcome?;
    for (index, comment) in payload["item"]["comments"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .enumerate()
    {
        if let Some(fields) = comment.as_object_mut() {
            fields.shift_remove("index");
            let mut indexed = serde_json::Map::new();
            indexed.insert("index".to_owned(), serde_json::json!(index + 1));
            indexed.extend(std::mem::take(fields));
            *fields = indexed;
        }
    }
    Ok(payload)
}
