# pm-rust

`pm-rust` is an independent, Rust-native implementation of the public
[`pm`](https://github.com/unbraind/pm-cli) workspace contracts for agents and
native applications.

The project is pre-release. Its current delivery slice reads workspaces and
creates, updates, comments on, closes, claims, and releases canonical items
against the published `pm` 2026.12.31 on-disk contract. Production code, tests, benchmarks,
and build tooling use Rust and typed test harnesses; the distributed binary does not require Node.js,
Bun, JavaScript, or TypeScript.

See [large tracker hot-path benchmarks](docs/NATIVE_HOT_PATHS.md) for `just bench`,
the generated 1k/10k/50k matrix, peak RSS, byte comparisons and known parity gaps.

See the [command and storage parity matrix](docs/CLI_PARITY_2026_10_2.md) and
[2026.10.7 pagination contract](docs/LIST_PAGINATION_2026_10_5.md) for supported
read flags and remaining gaps. The [explicit ownership contract](docs/OWNERSHIP_PARITY_2026_10_7.md)
details claim/release parity and its tested boundaries. The
[native selection and lifecycle contract](docs/NATIVE_SELECTION_LIFECYCLE_2026_10_13.md)
covers claim-next, start, pause and session principals. The
[2026.10.14 closure and safety contract](docs/NATIVE_PARITY_2026_10_14.md)
details closure fields, lock refusal, cyclic readiness, lineage and legacy cursors.

| Read surface | Native parity |
| --- | --- |
| JSON and TOON list / `Workspace::list_page` | Producer pages, offsets, query fingerprints, continuation envelopes, empty/final pages |
| Bounded JSON and TOON list | Output limits, budget compaction and omission receipts, snapshot continuations and stale refusal |
| Triage list | Built-in projection, token-budget ceilings, intent receipts and rebased cursors |
| Legacy SDK list methods | Existing native and unbounded envelopes retained |

Parity uses both real CLIs over shared fixtures. Every advertised producer cursor
resumes after the last emitted row, including when `--output-limit` trims a
`--limit` page ([pm-cli#1420](https://github.com/unbraind/pm-cli/issues/1420),
[pm-rust-8qbo](.agents/pm/tasks/pm-rust-8qbo.toon)). Explicit terminal output caps
still disclose withheld rows without inventing a cursor; lift that cap at the
same incoming boundary to finish the tail. `--after` accepts workspace
mutations, while `--output-cursor` refuses changed row snapshots. Combined
amount and budget ceilings bind the original uncapped snapshot, so unchanged
output-cursor replay works and deleted-identity fallback uses the emitted
producer position.
String compaction preserves split UTF-16 code units as escaped JSON, and full
list projections preserve stored extra metadata key order. Generated differential
checks and independent revert proofs are documented in
[the output parity receipt](docs/OUTPUT_PARITY_2026_10_7.md).

See the [November 11 oracle update](docs/NATIVE_PARITY_2026_11_11.md) for current refusal and output contracts.

See the [October 21 parity contract](docs/NATIVE_PARITY_2026_10_21.md) for lock-owner
recovery, strict mutation admission, ordering and cursor changes.

Native item mutations recover pending journals across operation names before
applying later edits. See [journal recovery](docs/CROSS_OPERATION_JOURNAL_RECOVERY.md)
for crash-state regressions and operator conflict remedies.

## Preview native item admission

`pm-rust preview-item-mutations` reads one strict JSON batch from stdin and
returns compact TOON (or `--json`) with one verdict per intent. The Rust SDK
exposes `Workspace::preview_item_mutations` and typed inputs in `admission`,
using the same strict JSON boundary as the command.

Run this in a tracker with the `demo-` prefix or adjust the IDs in the example file to match your tracker's prefix.

```sh
pm-rust preview-item-mutations --json < examples/item-admission.json
```

```rust
use pm_rust::{Workspace, admission::AdmissionBatch};
use std::path::Path;

let batch = AdmissionBatch::from_json(include_bytes!("examples/item-admission.json"))?;
let workspace = Workspace::discover(Path::new("/path/to/project"))?;
let preview = workspace.preview_item_mutations(&batch)?;
println!("{}", pm_rust::stringify_json(&preview, false));
```

The [complete example](examples/item-admission.json) previews creation followed
by an update to that new candidate. Candidate documents stay in memory. The
preview writes neither tracker files nor scratch files, runs no recovery,
acquires no locks, and needs neither Node nor Git. It always evaluates current
source state; there is no saved plan, replay journal or idempotency cache.

The declared v1 slice uses canonical `{op,id,options}` intents and an explicit
batch `author`. Creates require a full ID, title, built-in `type`, canonical
active/draft `status`, integer `priority` (0..4), `createMode: "progressive"`,
`unset: ["parent", "assignee"]` and `allowDuplicate: true`. Description,
CSV tags and body are optional. This uses the published CLI spelling
`--unset parent --unset assignee`; placeholder scope tokens such as `none`
are refused. These scope assertions prevent ambient focus
from choosing a parent; similarity bypass is explicit. Existing create targets
are read and adopted as `unchanged`, matching the core coordinator. This is
adoption of current state, not proof that the incoming content matches it.
Compensation-marked close reasons refuse for explicit history review.

Updates require at least one explicit replacement among title, description,
status, priority, CSV tags and body. Metadata-only empty updates accepted by the
core coordinator are outside the native write contract and refuse here.
Status decisions use the native registry's roles and configured close target.
Strict ownership protects every scalar update and annotation, including
no-op replacements; previews return `ownership_conflict` with a remedy. A
configured close target retains an enabled governance close-reason requirement
even with an active/draft role and returns `close_reason_required`; use the
published close API for it. Configured closure creates and updates are outside
the supported parity slice and have independent native refusal checks. Published
preview versions differ on these unsupported operations, so they cannot serve
as the oracle for the native close-reason requirement. Aliases, terminal/blocked
transitions, reopening, unblocking and dependency-sensitive transitions refuse
with a remedy directing callers to the published SDK. Custom field/type
schemas, metadata requirements and type workflows also return an explicit
`unsupported_schema` row. Unknown fields, JSON null options, duplicate keys,
noninteger numbers and unsupported operation kinds refuse the request before
source access; there is no import-format inference. The conformance oracle is
the repository-pinned published pm CLI 2026.12.31, independently of the current
registry release.

`diagnostics` reports `index`, `id`, `op`, `state`, `code`, `field` and `required`.
`unchanged` describes current logical field values; applying later can still
write timestamps and audit history. A missing title returns `required_field`; a missing update target returns
`item_not_found`. A failed target suppresses its later intents with
`prior_target_refused`; unrelated rows are still checked. `ok` is false when any
row refuses. A successfully delivered diagnostic batch exits 0 even when `ok` is
false. Request, source and resource failures exit 2 with JSON on stderr,
including the remedy and the same limits. No rows are silently truncated.

| Reported hard limit | Ceiling |
| --- | ---: |
| Request bytes (`input_bytes`) | 262,144 |
| ID or author UTF-8 bytes | 128 |
| Over-limit detection bytes per bounded reader | 1 |
| Intents | 100 |
| Source bytes per observation (items plus configuration) | 16,777,216 |
| Source item rows | 10,000 |
| Visited directory entries per observation | 100,000 |
| Nested item directory depth | 32 |
| Complete output bytes in either format, excluding one newline | 65,536 |

IDs and the author are at most 128 UTF-8 bytes. Request strings share the total
request-byte bound. Every receipt includes all limits and measured input bytes,
source rows/bytes and visited entries. Typed SDK calls measure canonical JSON
input size; CLI receipts measure original stdin bytes. Source reads admit only
regular UTF-8 item files and regular tracker-relative JSON schema files; source
limits or integrity failures return no partial preview.
Each source file is captured once per observation, even when settings and several
schema roles share it. Every derived view uses those same bytes, and the final
observation detects a visible replacement. Embedded item IDs must match their
filenames so that admitted targets resolve through the SDK. Mismatches return
`admission_source` with a repair remedy; legacy list/export reads remain available
for inspection. Targeted native writes and journal recovery enforce the same
identity rule.

Native apply and preview share document preparation, normalization and encoding.
Two bounded source observations refuse visible interleaving with
`admission_source_changed`. This does not establish atomic isolation, detect all
ABA changes or reserve a later commit. Extensions, hooks and pending recovery
remain unvalidated and are named in `unresolved_commit_constraints`. Ordinary
SDK/CLI writers do not share `commitWorkspaceTransaction`'s transaction lock
(pm-cli #1620). Any consumer that later applies must re-read each target and its
growing history revision immediately before every write, revalidate retries,
and acknowledge the remaining check/write window. This command applies nothing.

## Explain native query cost

Run `pm-rust explain list` (TOON) or `pm-rust explain list --full --json` before
requesting a large result. The native SDK exposes `Workspace::explain_list` with
typed requests, bounds and refusals. Plans disclose candidate files, source I/O
and actual projected decoder-input work; output bytes, heap use and time remain
unknown. Planning itself scans bounded source bytes and performs zero mutations.
The bounds require unchanged files and do not certify valid items or reserve state.

See the [contract and remedies](docs/QUERY_COST.md) and
[SDK example](examples/query_cost.rs). Brief projection reduces decoder work on
body-heavy trackers; output/page limits alone do not reduce source scanning.

## Embeddable bounded read sessions

`Workspace::read_session` freezes a private disk-backed snapshot, strictly decodes
all items and checks unique identities before serving any context. Native hosts
pull `SessionPage` values with backpressure; no Node, Bun, Git or background worker
is required. The session reuses canonical list pagination, lifecycle registries,
output budgeting and lossless JSON/TOON codecs. Its receipt certifies the admitted
snapshot and completion of **brief projected context**, not full-field delivery.

```text
cargo run -- read-session --memory-bytes 536870912 --page-items 20 --output-tokens 4000 --json
cargo run --example read_session -- path/to/project
```

JSON emits one compact `{output,receipt}` frame per line. Default TOON emits a
receipt and canonical page followed by `---`. An optional `--cancel-file` marker
requests cancellation before admission or between pages; removing it allows a new
CLI invocation. SDK callers can share `SessionCancellation` across threads or call
`ReadSession::cancel()` for immediate cleanup while idle. Drop and terminal pulls
attempt snapshot cleanup; explicit calls report storage failures. See the [embedding contract](docs/BOUNDED_READ_SESSIONS.md) for
accounting limits, cancellation latency, integrity boundaries and typed remedies.

## Native incremental changes

`pm-rust changes [--cursor <opaque>] [--limit 20] [--output-bytes 65536] [--json]`
returns a bounded page of canonical mutation facts and a continuation cursor.
`changes::ChangeReader` and `LocalChangeAdapter` provide the same pull interface
for Rust consumers over the existing authorized adapter ABI. Per-stream prefix
cursors retain equal-time/backdated appends and refuse stale history explicitly.
No tracker writes, Node, Git, shared checkpoints or background polling are needed.
See [cursor semantics and resource bounds](docs/native-changes.md) and the
[SDK example](examples/changes.rs). The [validation report](docs/native-changes-validation.md)
records SDK comparisons, seeded sequences, revert proofs and public-data numbers.

## Native capability discovery

Run `pm-rust capabilities` once for the compiled native command surface and its SDK entry points,
or `pm-rust capabilities --json` for compact JSON. The versioned
`pm-rust/capabilities/v1` response includes accepted flags, aliases, positional
arity, defaults, enum choices, conflicts, value delimiters, output dimensions,
SDK entry points, backend preconditions and recovery JSON Schemas. Its command
parser is the same definition used by execution. Root workspace options precede
the command; they are not inherited flags.

```sh
pm-rust capabilities --json
pm-rust capabilities --operation list --json
pm-rust capabilities --operation read-session --output-bytes 16384
```

The default response is complete, with a hard ceiling of 131072 encoded bytes
including its newline. `--output-bytes` admits 1024..131072 bytes and bounds both
encodings. A small ceiling produces a typed refusal with recovery arguments,
never a truncated availability list. `--operation` selects an exact canonical
name and restricts both backend operation lists; absent commands and flags are
unsupported. TOON and JSON decode to the same typed response. Omitted argument
arrays mean empty, omitted boolean fields mean
false, and an omitted minimum arity means zero. Hidden deterministic fixture
flags remain marked as hidden.
Help and version control flags retain the parser's text output.

Each operation links a real invocation receipt and identifies either an
`oracle_slice` with its differential receipt or a `native_only` addition. The
oracle version identifies those tests; it does not imply the full host surface
is supported. Per-operation scope describes exclusions, including unsupported
test execution, generic relationship mutation and import/export/sync. Some source,
parser and operating-system errors remain plain text; structured recovery schemas
name their actual output streams and preserve the existing error types.

`native_directory: compiled` describes code support and its tracker/policy
preconditions. An injected backend has no available operations by default.
`--adapter` accepts an explicit strict JSON `pm-native-adapter/1` manifest and
returns only its granted, selected operations as `declared_only`. This is
authorization metadata, without a connectivity probe or permission to execute; the CLI does
not dispatch remote operations. Existing native adapter admission is reused.

Rust callers use `discovery::discover_capabilities(&DiscoveryRequest::default())`.
`DiscoveryRequest::from_json` admits one strict request of at most 8192 bytes,
requiring JSON objects for the request and any adapter declaration, and
rejecting unknown fields, duplicate keys, invalid versions and numeric domains.
[`examples/capabilities.rs`](examples/capabilities.rs) emits the same inventory as
the CLI. Discovery opens no tracker or transport and requires neither Git nor
Node, so it also works before initialization and on read-only tracker copies.
See [validation and overlap evidence](docs/native-capability-discovery.md).

## Without git

Native capability discovery also works without an initialized tracker, Git or Node.

Native item admission previews work in a plain tracker directory with no Git executable.

Incremental change pulls work on a plain tracker with no Git or Node executable.
Adapter compatibility checks work without a tracker or Git. Query cost explanations, read sessions and
workspace discovery, list/get/search/context/history/dependencies, item mutations,
ownership and linked artifacts work in plain directories. Concurrent writers share
the same tracker and retain every admitted item edit and append-only history entry.
The multi-process write contract tests 50 writers against one such tracker without
a Git executable. Native `context` refuses trackers with 10,000 or more items;
see the [large tracker limits and benchmark protocol](docs/NATIVE_HOT_PATHS.md).
Linked-test branch provenance is optional and inspects Git only when a repository
marker exists. GitHub synchronization and Git history tooling require a Git
repository and are outside the distributed native command slice.
Evidence recorders and the [receipt commit gate](docs/EVIDENCE.md) require Git
and a reachable origin; the crash corpus itself still runs in plain trackers.

## Crash-consistency differential corpus

The TypeScript SDK in [`scripts/crash-harness.mts`](scripts/crash-harness.mts)
and `just crash` compare real native processes with the locked pm-cli 2026.12.31
oracle. On Linux, strace injects SIGKILL at every declared per-task `rename` and
`fsync` entry ordinal observed in uninterrupted update/comment reference runs.
Each case starts after an acknowledged synthetic create, restarts through a
different operation and returns to the original one, and checks exact item/history bytes, immutable history
prefixes and recovery receipts. These commands work in plain directories without
a Git executable. The source tracker is read only; all mutations use disposable
non-git clones.

```bash
just oracle-install
cargo build --locked --bin pm-rust
just crash --native target/debug/pm-rust --artifacts .crash-failures --json
```

Default TOON and compact JSON contain bounded counts and per-case outcomes;
`--full --json` adds durable-byte and receipt hashes. Exit codes are 0 for full
conformance, 1 for measured failures, and 2 for typed setup/boundary refusals with
remedies. Failures retain a minimal synthetic tracker, the acknowledged/recovered
probe bytes and a replay manifest under the ignored artifact directory. Original
histories are never repaired or rewritten. A read-copy failure is independently
replayed on a synthetic tracker before retaining evidence.

See the [SDK, read-copy and replay example](docs/CRASH_HARNESS.md) for the declared
boundary scope and measured results. Process-kill evidence does not establish
power-loss durability. Different syscall ordinals across runtimes do not denote
the same semantic phase; the receipt reports each runtime's observed counts,
including zero `fsync` calls in the published implementation.

## Current native slice

[Native context intents](docs/NATIVE_CONTEXT_INTENTS.md) describes the intent defaults, receipts and refusal boundaries.

```text
cargo run -- --workspace /path/to/project list --status open
cargo run -- --workspace /path/to/project list --type Feature
cargo run -- list --json --limit 20 --output-budget unbounded
cargo run -- list --limit 20 --tag rust --sort updated --order desc
cargo run -- list --cursor "$NEXT_CURSOR" --limit 20 --output-budget unbounded
cargo run -- list --json --for triage --token-budget 1000
cargo run -- context --limit 10
cargo run -- context --for orient
cargo run -- context --for handoff --activity-limit 3 --json
cargo run -- context --depth deep --limit 10
cargo run -- context --limit 10 --token-budget 4000 --json
cargo run -- history pm-example --limit 10
cargo run -- history pm-example --verify --strict-exit --json
cargo run -- deps pm-example --json
cargo run -- search "native search" --limit 20 --json
cargo run -- search "Unicode café" --type Feature --status open --tag rust
cargo run -- search "native" --after "$NEXT_CURSOR" --output-budget unbounded
cargo run -- files pm-example --add path=src/lib.rs,note=Implementation --author agent
cargo run -- docs pm-example --add path=README.md --author agent
cargo run -- test pm-example --add 'command=cargo test,path=tests/example.rs' --author agent
cargo run -- files pm-example
cargo run -- test pm-example --remove-index 1 --author agent --json
cargo run -- --workspace /path/to/project list --json --output-budget unbounded --output-limit unbounded --all
cargo run -- --workspace /path/to/project get pm-example
cargo run -- --workspace /path/to/project create --id pm-example --title "Native item" --type Task --author agent
cargo run -- --workspace /path/to/project update pm-example --title "Renamed" --priority 1 --author agent
cargo run -- --workspace /path/to/project comment pm-example "Status note" --author agent
cargo run -- claim pm-example --author agent --json
cargo run -- release pm-example --author agent --json
cargo run -- --workspace /path/to/project close pm-example --reason "Done: shipped" --author agent --resolution "Fixed" --expected-result "Expected" --actual-result "Observed" --validate-close strict --json
```

Projections, filters, field diffs, integrity checks, and deferred host controls
are documented in the [history read contract](docs/native-history-output.md).

List pagination uses the pinned 2026.12.31 oracle in both JSON and default TOON.
Configured lifecycle roles and declarative custom hierarchy kinds are resolved
before selection; see [configured list registries](docs/CONFIGURED_LIST_REGISTRIES.md).
Parent and tag filters and all six published sort fields run before slicing;
`--order desc` also reverses the default tie-break ordering. `--cursor` is a
native alias for the oracle's `--after` spelling. Producer cursors tolerate row
edits; snapshot-bound `--output-cursor` rejects changed projected rows. TOON
budgets measure rendered UTF-8 bytes, including table compaction; defaults are
4,000 tokens for TOON and 6,000 for JSON. See
[the mixed-status pagination receipt](docs/LIST_PAGINATION_2026_10_15.md) for the 270-item
walks and negative controls.

The library discovers `.agents/pm` from a workspace, nested directory, file, or
tracker root; strictly decodes TOON item documents; retains unknown package
fields; rejects merge markers and duplicate IDs; and returns deterministic JSON
projections. Create uses explicit IDs, per-item ownership locks, synced
same-directory atomic writes, a durable recovery journal, canonical history,
and exact post-document hashes. See
[the compatibility contract](docs/COMPATIBILITY.md).

Keyword search and the item `files`, `docs`, and `test` collection commands are
native. Search ranks weighted literal occurrences across item text, including
comments, notes, learnings, reminders, events, dependencies and plans; exact IDs,
title words, phrases and all-term coverage carry the oracle's bonuses. Collection
edits read the current item under its writer lock, skip no-ops, and append
canonical history through the existing recovery journal. See the
[search and collections contract](docs/NATIVE_SEARCH_COLLECTIONS.md) for tested
flags, selectors, refusal differences and concurrency evidence.

`context` at brief, standard, deep and full depth, append-only `history`, and dependency
tree/graph/context `deps` reads are native. See the [orientation contract](docs/NATIVE_ORIENTATION.md) for
supported flags, integrity behavior, explicit refusals and measured latency.

Rust formatting, strict Clippy (deny warnings, pedantic), complete
private-item rustdoc coverage, a native Rust identity-audit gate, and tests
run on Linux, macOS, and Windows. Each platform also gates the dependency
audit, generated changelog, strict `pm health`, the `release:check` aggregate
gate, and 100 percent line, region, function, and branch coverage.

Publication and automated releases remain disabled until a maintainer
explicitly approves publishing. The daily release workflow is present and
correct but cannot fire without the `PM_RELEASE_APPROVED` repository variable
being set to `true`.

### Bounded parity

The triage list compares first-page and replay bytes against the published
oracle, including receipt overhead that forces a shorter second projection.
Output cursors bind the original first-pass row prefix. Cursor-named fields
inside item metadata follow the ordinary string budget at tight and wide
limits. These cases track the published fixes for
[pm-cli#1753](https://github.com/unbraind/pm-cli/issues/1753) and
[pm-cli#1754](https://github.com/unbraind/pm-cli/issues/1754).

### Identity audit gate

A native Rust identity-audit gate (`tests/identity_audit.rs`) scans every object
**in the local object store** — via `git cat-file --batch-all-objects`, so both
objects reachable from refs and any unreachable (dangling or orphaned) ones that
store holds — for author and committer identities, and fails closed on any
identity not listed in
[`.github/approved-git-identities.txt`](.github/approved-git-identities.txt).

**What CI can and cannot prove.** Workflow jobs check out with `fetch-depth: 0`
and `fetch-tags: true`, which fetches the complete *reachable* history — so in
CI the gate covers every commit on every ref and tag. It does **not** cover
objects that are unreachable on the server: a clone never transfers dangling
objects, so they cannot be in the runner's object store to scan. The
unreachable-object capability therefore protects a run against a repository that
actually holds such objects — a maintainer's local clone, or a forensic mirror —
and CI's guarantee is the narrower reachable one. Treat a green CI run as
evidence about refs, not about the whole upstream object database.

### Changelog and release tooling

The root `package.json` exposes `npm run release:check` and
`bun run release:check` aliases for the unchanged native gate. Changelog and
release-note targets remain available through the [`justfile`](justfile):

```bash
just changelog
just changelog-full
just changelog-check
just release-notes
just release-check
```

| Command | Behavior |
| --- | --- |
| `just changelog` | Prepends a release section to `CHANGELOG.md`. |
| `just changelog-full` | Rebuilds the changelog from all release tags. |
| `just changelog-check` | Checks that the committed changelog matches the generated version in CI. |
| `just release-notes` | Prints notes for the current release window. |
| `just release-check` | Runs formatting, Clippy, documentation, tests, coverage, audit, and changelog checks. |

The changelog heading date is fixed (not clock-derived) so the gate produces
identical output across all timezones.

Runners without `just` can use `npm run changelog:full --prefix tests/oracle`
and append `-- --check` to verify the result. Both entry points use
`scripts/changelog.mts`, which installs the tools locked in `tools/changelog` and
reads the fixed date and item URL base from the justfile. Gated issue sync and closeout use this npm entry point.

#### Without git

Regular tracker reads and writes work in plain directories. Changelog generation
from release tags needs Git history and a Git executable; the wrapper identifies
this prerequisite before invoking the generator.

Work is managed in this repository with the latest `pm` CLI under
`.agents/pm/`. The ecosystem-level lineage is the private companion item
`pm-cli-website-204t`.

## Development

The published parity oracle is pinned to exactly 2026.12.31 in
`tests/oracle/package.json` and installed from its committed `package-lock.json`.
Both local runs and every CI matrix job use `npm ci`; the lock records the
registry tarball and integrity, including the bundled runtime closure. This
avoids the transitive range drift described in
[pm-cli#1417](https://github.com/unbraind/pm-cli/issues/1417).
Dependabot tracks this manifest; oracle upgrades must also update the native
compatibility version and tooling contracts. Changelog generation keeps its
separate exact pm-changelog/CLI pairing.

Set up the locked oracle in the shell you will use for the checks.

```bash
npm ci --prefix tests/oracle --ignore-scripts
export PM_NODE_CLI="$PWD/tests/oracle/node_modules/@unbrained/pm-cli"
export PM_RUST_REQUIRE_PUBLISHED_CLI=1
```

After setup, check pagination and then run the aggregate release gate.

```bash
cargo test --locked --test pagination_differential

just release-check
```

`just release-check` installs the oracle from the lockfile and selects it by default. To run the individual checks, first run the oracle setup block above in the same shell so the comparisons require the locked CLI. If `PM_COMMAND_SHELL` is set in that shell, run `unset PM_COMMAND_SHELL` too: the tests expect the quoting of the default shell.

```bash
cargo fmt --all -- --check
cargo clippy --locked --all-targets --all-features -- -D warnings
RUSTDOCFLAGS='--document-private-items -D missing-docs' cargo doc --locked --all-features --no-deps
cargo test --locked --all-targets --all-features
cargo +nightly-2026-08-06 llvm-cov --locked --branch --all-targets --all-features --json --output-path coverage-branch.json
jq -e '.data[0].totals.lines.percent == 100 and .data[0].totals.functions.percent == 100 and .data[0].totals.regions.percent == 100 and .data[0].totals.branches.percent == 100' coverage-branch.json
cargo audit
node tests/oracle/node_modules/@unbrained/pm-cli/dist/cli.js merge install
node tests/oracle/node_modules/@unbrained/pm-cli/dist/cli.js health --check-only --require-merge-drivers --strict-exit
```

## License

MIT. See [LICENSE](LICENSE).

## Portable native adapter ABI

Rust embeddings can use an explicitly supplied `NativeAdapter` through
`native_adapter::NativeAdapterClient`. The `pm-native-adapter/1` contract
exchanges bounded UTF-8 JSON bytes, with typed get, paginated list, claim and
release requests. It requires neither Git nor Node. The caller supplies an
existing authorized backend transport; core SDK semantics and pm-web/MCP
transports retain their ownership.

The client checks the exact ABI, declared capability, arguments and frame
ceiling before dispatch. It makes one exchange, preserves canonical backend
output (including refusal, omission and mutation receipts), and never retries.
A successful response can describe a skipped claim or a peer's success; inspect
the canonical receipt before proceeding. `AdapterRefusal.dispatched` distinguishes
preflight refusal from an uncertain dispatched outcome. Reconcile authoritative
receipts before retrying an interrupted mutation.

`pm-rust adapter-check [--json]` reads a transcript from stdin and emits a compact
TOON or JSON compatibility receipt. It works without a tracker. It validates
recorded responses supplied as exact `reply_bytes` arrays without replaying them; `dispatched: false` and
`receipt_scope: abi_compatibility_only` are explicit. It does not certify backend
authorization, durable writes or corpus completeness.

```sh
pm-rust adapter-check --json <<'JSON'
{"manifest":{"abi":"pm-native-adapter/1","capabilities":["get"],"max_frame_bytes":1048576},"request":{"abi":"pm-native-adapter/1","request_id":"read-1","operation":{"action":"get","id":"demo-1"}}}
JSON
```

See the [ABI and adapter obligations](docs/native-adapter-abi.md) and the
[compilable read adapter example](examples/native_adapter.rs). Build the example
with `cargo build --locked --example native_adapter`, then pass an explicitly
authorized tracker directory as its argument and one `AdapterRequest` on stdin.
Replace its `exchange` implementation with the existing authorized transport
when embedding against a remote backend. The example grants only get and list.

The expanded crash corpus includes history-path `openat` cuts and native runtime
journals. Historical same-operation receipts do not establish complete recovery
conformance; the locked published oracle still has measured history-open failures.

The repository check `node scripts/crash-history-prefix.mts` requires Git and
compares every changed history stream with `origin/main` as exact bytes. It
accepts appends, new item streams and verified lossless PM repairs. For an
owner-approved redaction, commit the item, literal,
replacement, reason (the audit message), approval, author and audit record hash
to `.github/history-redactions.json`. Reviewers can compare the marker with the
item history. The gate checks the committed rule, reconstructs the ordered
prefix with the pinned PM oracle, and verifies the full stream and its paired
item. A later append must also pass replay. Tracker commands and `just crash`
continue to work in plain directories without Git.
