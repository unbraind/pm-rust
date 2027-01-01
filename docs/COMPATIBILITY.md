# Compatibility contract

The current `pm-rust` slice is a native read-and-mutate compatibility
implementation for the published `pm` 2026.12.31 workspace format. Read flag boundaries and remaining
command gaps are enumerated in [the parity matrix](CLI_PARITY_2026_10_2.md).

## Supported

- ancestor discovery through the `.agents/pm/settings.json` marker;
- direct tracker-root discovery;
- trackers created directly in a folder by `init` with an explicit path. The folder
  counts when its `settings.json` has pm's `id_prefix`, so editor settings do not.
  Items are read from every subfolder except the support folders and any `.agents` or `.git`,
  while the published CLI reads its type folders only;
- explicit paths: `--workspace`, `--path` and `--pm-path` select the named tracker or
  the `.agents/pm` directly below the path. Other paths are refused with the published
  diagnostics, except for the published hint at trackers in neighbouring folders. Only
  a call without a path looks in the folders above;
- strict TOON item decoding;
- the JavaScript TOON encoder's canonical empty-array spelling (`field: []`);
- required core metadata and the priority range `0..=4`;
- arbitrary runtime item types and statuses;
- lossless retention of unknown core and package metadata;
- recursive item folders, stable ID sorting, and exact ID/status/type filters;
- conflict-marker, duplicate-ID, malformed-document, and missing-item failures;
- deterministic JSON for full-item and list projections.
- compact native keyword search with weighted ranking, selection and bounded
  JSON/TOON continuations;
- native file, document and linked-test collection lists and transactional
  additions/removals with canonical history and no-op preservation;
- explicit-ID creation for every canonical built-in item type;
- in-place field updates, comment appends, and closes that write the same
  canonical TOON item bytes and `item_hash_version: 3` history records as
  the published CLI, including argv-derived `agent_provenance` roles;
- canonical metadata ordering for storage, diffs, and hashes, matching the
  published `ITEM_METADATA_KEY_ORDER` contract;
- a lock wait budget (`locks.wait_ms`) retried by every mutation before a
  lock-conflict failure;
- exclusive per-item locks with stale-lock cleanup allowed only by an explicit
  force request after the configured TTL;
- synced same-directory temporary writes and parent-directory syncs on Unix;
- a durable create journal that completes a missing item/history half after a
  crash, removes a transaction that committed both halves, rolls back a
  transaction that committed neither, and refuses to overwrite foreign bytes.

## Deliberately unsupported

Item deletion, item moves between type folders, lifecycle workflow validation
beyond terminal-status refusal on close, and general history replay are not
exposed. Identity attribution includes asserted/configured authors,
environment-detected harnesses and the bounded Codex/Claude local probes
described in [the search and collections contract](NATIVE_SEARCH_COLLECTIONS.md).
Close requires a non-empty closing
summary because the published default governance policy does. Update accepts
whole-field replacements of title, description, status, priority, tags, body,
resolution, expected result and actual result. Adding a command
before its safety and differential fixtures exist is treated as a compatibility
failure, not progress.

## Conformance evidence

Repository tests use real filesystem layouts, nested folders, symlink escape
attempts, invalid documents, duplicate IDs, extension fields, CLI black-box
execution, and property-generated exact-ID filters. Manual acceptance runs the
compiled binary against the private mature companion tracker without copying
its contents into this public repository. Only aggregate counts and
contract-level results may be recorded publicly. Create conformance additionally
uses an exact official-SDK differential fixture, recorded from 2026.8.7 and
carried forward: the published CLI moved `item_hash_version` from 2 to 3 in its
2026.8.24 release, and every other byte of that fixture — `before_hash` and
`after_hash` included — is unchanged, so only the epoch marker was updated.
The fixture is generated under its reproducible workspace clock, simultaneous process writers,
every recovery presence state, stale-lock ownership races, closed output pipes,
and real filesystem failures.

The former Rust `toon-format` 0.5 encoder serialized empty arrays as `field[0]:`;
0.6.1 already emits the canonical JavaScript `field: []` spelling. The obsolete
write-side translation is removed. The reader retains its exact empty-array
dialect adapter before strict decoding; scalar strings containing the same
characters are untouched.

Scalar quote normalization uses the supported `needs_quoting(value, ',')` API.
TOON v4.1 distinguishes the encoder's numeric-like grammar from numeric decoding:
`05` remains a quoted string even though the decoder also accepts it unquoted
as a string; `0.` is unquoted and stays a string. The previous decoder probe
depended on 0.5's lenient number parsing and is unsuitable for 0.6.1. Strict
document decoding remains enforced. The live 2026.12.31 oracle compares complete
item and history bytes for scalar fields, tag arrays and tabular comment cells;
the original golden list envelopes and mutation fixtures remain unchanged.
See [the upgrade and candidate assessment](TOON_UPGRADE_2026_10_9.md).

## Published CLI oracle

The differential, benchmark, and crash harnesses use the exact published
`@unbrained/pm-cli@2026.12.31` package. The bounded Linux comparison covers
claim evidence and release after close, scoped refusal guidance, workflow
progress and static extension health, and list continuation replay. The
historical matrix and platform reports above retain their original dates.

Writers hold an empty or partially written lock receipt during its ten-second
initialization window. An unreadable Unix receipt can be replaced only after
the tracker TTL has elapsed and the caller requests a forced recovery. The
ownership refusals name the defect of such a receipt instead of an owner, and
the file to remove when no pm command is running any more. The host identity
in a receipt includes a time namespace other than the initial one, and a
procfs that numbers the processes of an outer PID namespace gives no identity.
An incomplete final history record refuses a write with
`history_tail_incomplete`. A complete final JSON object without its newline
gets a separator before the next record is appended. Recovery completes its own
record when a crash cut it off.

A strict close over open children reports `close_validation_active_children`
and gives a scoped command to inspect them. When the tracker records linked
test runs, a latest failed run for a currently linked command reports
`close_linked_test_failed` in strict mode and a warning in warn mode. Both
refusals have the readable form without `--json`, and their commands name an
author only when the caller did.

A duplicate mark leaves with the closure that set it: a later closure drops
`duplicate_of` with the reason and the evidence pm wrote for it, and keeps
evidence of the caller. A schema field that stores the mark keeps it on active
work. An item in a status with the role `terminal_done` keeps its completion
time when it is closed.

`start-task` and `pause-task` on a terminal item clear the closure evidence
including the duplicate mark, and bring back the expected and actual result and
the plan mode that the history records from the last active state. The receipt
names both. Taking an item that is in the start status already judges its open
blockers, and a row of the older kind `depends_on` gets the command that
removes it. A keyword search names its `total` unless its limit is 0.

`update --status` returns an ended item to active work in the same way, and a
value of the same update wins over the one that comes back. Between two end
statuses the evidence stays. Only the completion time follows the work: an item
that is done receives it, and one that is canceled loses it. Canceling also
releases the claim. An update to the close status is a closure. It needs a
message as its reason, obeys the close policy and stores its other fields in
the same record; naming the close status of a closed item again reports
`terminal_state_unchanged`. Each spelling of a status is stored as its id, and a
name that no status has is refused. Every command refuses an id that names no
item with `item_not_found` and exit code 3.

Three known differences remain. Recovery commands of the published CLI name an
explicit tracker by its path relative to the current directory, and by nothing
where that directory selects it; native ones repeat the path as the caller
typed it. Native `create`, `update`, `comment`, `close` and the status step of
`start-task` and `pause-task` report a held lock without its owner. Native
`update --status in_progress` starts an item although a blocker is open, which
the published one refuses without `--force`; native `start-task` refuses it.

Resumed list, context and keyword search pages retain `has_more` alongside
the continuation contract. The flag is true when the producer reports more
rows or intent compaction supplies a new cursor. A final page reports
`has_more: false`, even when the producer omits `next_cursor`.

When `--output-limit` cuts a list or search page, an existing producer
cursor moves to the last row delivered. If the cursor cannot be moved,
`applied_bound.recovery` gives the CLI, SDK and MCP limit needed to recover
the selected rows. On an `--output-cursor` replay this limit covers only
the remaining rows. The recovery fields count toward the output budget.
Bounded triage omits this hint because changing the limit can change the
selection. Explicit `--output-budget unbounded` allows the hint.

A close that clears a claim held by another principal reports
`claim_released:<id>:<assignee>` and `released_claim` with the previous
assignee and principal, including when `--force` is set. Strict ownership
still refuses that close unless `--force` is present. An already-terminal
close refusal binds its evidence update with `--expect-hash` of the revision
it observed. The retry preserves supplied values for missing fields and
keeps values starting with a dash attached to their flag, as in
`--actual-result=--literal`. Stored evidence stays intact. See the
[2026.12.27 oracle refresh task](../.agents/pm/tasks/pm-rust-oracle-1227.toon).

Native `update` and `Workspace::update_with_options` accept a revision guard
for the item being updated. Pass its `item_hash` as `--expect-hash` or
`UpdateOptions::expect_hash`. The locked writer checks the document before
replaying any journal and again against the update's before-image. A stale
guard returns `item_revision_conflict` (exit 4). The single-item interface
also accepts `<id>=<item_hash>` for that same item.

The printed `pm get` commands require the published pm CLI. Use
`pm get <id> --fields item_hash --json` in the same tracker. Native
`pm-rust get` accepts neither flag and cannot yet return `item_hash`.
The [native revision read](../.agents/pm/tasks/pm-rust-native-get-item-hash.toon)
is tracked separately.

An initially stale guard leaves pending journals alone. If recovery completes
an earlier write and advances the revision, the second check reports that
write and declines the requested update. Update receipts count each changed
field once, including a replacement of multiple tags, and exclude the
automatic `updated_at` change.

Native refusals record the attempt in `recovery.attempted_command`. The
readable diagnostic keeps line breaks and cleans other control characters for
terminal display. The exact values are in `recovery.normalized_args`.
Recovery advice is shown as a shell command only when it can be reproduced
exactly. Otherwise, use `recovery.suggested_retry_args` in JSON when available
or follow the manual steps for the same tracker. An explicit UTF-8 tracker
alias remains usable. Recovery omits any record or command that needs a path
that cannot be encoded as UTF-8. Give the affected directory a UTF-8 name to
get the omitted commands. If a refusal reports that a step already completed,
continue with the failed step only.
Redaction drops a retry and its arguments together if it changes either one.
Masking only a stored note leaves clean repair choices available.

Native context accepts multiple section choices as repeated `--section` flags.
The published CLI also accepts several space-separated choices under a single
flag. That variadic spelling remains outside the native command slice.

Native context keeps these bounded exceptions for extension diagnostics and
identity refusals:

- With extension health enabled, a missing manifest or a schema-invalid
  manifest such as `{}` produces a degraded copy. Native context refuses
  invalid JSON and unreadable or oversized manifests because it cannot rule
  out a ranking override, even with `--no-extension-health`. An incomplete
  extension inventory produces a degraded row for the affected scope.
- Offline update evidence needs the discovered directory, normalized name and
  manifest version to match its managed record. There is no maximum age.
  The five-minute tolerance only rejects `checked_at` timestamps more than
  five minutes ahead of the context request's clock. The identity mismatch
  is tracked in [pm-cli#1824](https://github.com/unbraind/pm-cli/issues/1824).
- When rejecting an identity redacts a separate argument, native recovery
  tells the caller to check those arguments before replay. The evidence and
  regression controls are recorded in the
  [oracle refresh task](../.agents/pm/tasks/pm-rust-oracle-1205.toon).
