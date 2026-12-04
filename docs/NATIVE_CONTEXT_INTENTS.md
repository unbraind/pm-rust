# Native context intents

Tracked by [pm-rust-context-intents](../.agents/pm/features/pm-rust-context-intents.toon)
under [pm-rust-s6j4](../.agents/pm/tasks/pm-rust-s6j4.toon).
The parity tests use the shared oracle locked in `tests/oracle`.

`context --for orient` selects hierarchy, blockers and activity at standard depth,
with a 3000-token declaration. `context --for handoff` selects activity, progress
and blockers at deep depth, with a 2200-token declaration. Explicit `--depth`
or repeated `--section` controls override section defaults. `--activity-limit`
controls retained history rows. The SDK exposes the same controls through
`ContextOptions` and `Workspace::context`.

The intents derive row ceilings from their token budgets, cap larger requested
limits and disclose the original request, effective limit and recovery budget.
Smaller explicit limits bind. Intent estimates and the final read-output ceiling
measure the requested JSON or TOON wire representation. The CLI uses TOON by
default and accepts explicit `--format toon` or `--json`.
After compaction, the intent omits the packet only if it exceeds the effective
token budget. The CLI prints the omission receipt to stdout and exits 2.
The `declaration_feasible` field compares the packet against the
built-in declared token budget. A larger override can deliver the packet even
when `declaration_feasible` is false. Such a delivery exits 0. Budgets below 256
receive a usage refusal.
Intent preparation and collection share the same numeric budget parser.
Option normalization uses ECMAScript whitespace: BOM is trimmed and NEL is
retained, so neither valid controls nor invalid numeric input change meaning.

Deeper sections retain high-level and low-level focus, dependency blockers,
agenda summaries and matching-corpus counters. Current activity uses the
published timestamp comparison before the captured clock, including its lexical
fallback for nonempty invalid timestamps and retained deleted-item streams.
Test-health summaries cover all matching active items independently of focus
packing, and disclose that scope. TOON automatic tables select the smallest
expanded, ordinary-table or compact list/null-column representation.

Native reads execute no extension code and write no tracker state. Core intents
refuse workspace `context-intents.json` declarations and installed extension
directories with `unsupported_native_context`, even when extension diagnostics
are omitted. Unknown intents receive the same typed native boundary. Ordinary
non-intent reads retain their established extension policy. Nonweekly recurrence,
non-UTC schedules, 10000-item memory rollups and uncertified derived ranking state
continue to refuse explicitly. Invalid scalar, array or null `context` settings
receive `unsupported_native_context`; the published schema-warning fallback
remains a follow-up. Missing and object-valued context settings remain allowed.

Remaining calendar, timezone, memory and derived recovery work is specified in
[pm-rust-context-calendar-memory](../.agents/pm/features/pm-rust-context-calendar-memory.toon).
Richer history, canonical output continuation, remaining filters and custom
intent declarations are specified in
[pm-rust-context-history-output](../.agents/pm/features/pm-rust-context-history-output.toon).

Producer `--after` continuations are native. Generic `--output-cursor` and
`--output-budget` controls require the published CLI and receive
`unsupported_native_option` when invoked natively. The parity tests compare
the delivered packets and recovery receipts for the supported controls.

Run the focused differential against the shared oracle:

```sh
just oracle-install
PM_TELEMETRY_DISABLED=1 PM_SENTRY_DISABLED=1 PM_RUST_REQUIRE_PUBLISHED_CLI=1 \
  cargo test --locked --test orientation_differential context_intent_receipts_match_published_status_and_bytes -- --exact
```

[Review decisions and historical measurements](https://github.com/unbraind/pm-rust/pull/154)
record the earlier implementation, oracle pins and corpus results.
