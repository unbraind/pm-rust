# Native incremental changes validation

The final local validation used a read-only, non-git copy of the public pm-rust
tracker from commit `fe42e9547a79f4f32e711cc23543c924d822af7d`. The source checkout
was never modified. The pinned 2026.10.21 SDK supplied the complete item count and
canonical mutation-event reference before the copy was made read-only. SDK-derived
reference caches are included in the subsequent unchanged-copy digest, while the
source file/byte counts below describe the original copied tracker.

| Measurement | Result |
| --- | ---: |
| Source items | 86 |
| Source regular files | 178 |
| Source bytes | 4,519,252 |
| Canonical events matched through the SDK | 2,266 |
| Native pages, maximum 20 records each | 114 |
| TOON checks | 2 |
| Idle-poll events / cursor changes | 0 / 0 |
| Total JSON delivery bytes | 1,334,728 |
| Largest JSON page including newline | 17,141 bytes |
| Largest cursor | 13,994 bytes |
| Validation wall time | 136,632 ms |

Every `(item_id, version)` appeared once. Canonical event projections matched the
SDK exactly. Native subprocesses had an empty executable search path: neither Git
nor Node was available. The source-copy digest was unchanged:
`f20dcb3171b2c5ac85783b64f6d617f901b7db08072530994bbe4991b6975241`.
The validated debug executable digest was
`ae704d131f748d91b4201339f7e2ad25880a5f7e3462c3d57ea98388d450a4ff`.
No executable or generated cache is committed.

The wall time covers 114 separate native CLI processes, two extra TOON reads and
an idle poll on a heavily loaded shared host. It is validation evidence rather
than a latency SLO. The local adapter revalidates bounded history prefixes; it
provides incremental delivery without claiming O(delta) source I/O.

Reproduce with an explicitly selected public tracker:

```sh
cargo +1.90.0 build --locked --bin pm-rust --example changes -j 2
node scripts/native-adapter-changes-validate.mts \
  --source public-tracker/.agents/pm --binary target/debug/pm-rust
```

The deterministic model runs 500 random operation sequences, including older
input replay, random append bursts, equal/backdated timestamps, foreign authors,
custom operations and statuses, relationships, whitespace/CRLF variants, cursor
restarts and older-cursor retries. It compares canonical fields read back through
`Workspace::history` with an independent per-stream delivery model. Model JSON and
TOON pages round-trip through their decoders and share the producer's page
validator. No import/export/sync, item mutation, status-role decision, ambient
scope default or journaled write plan is introduced by this feature.

Additional cases inject peer appends at every native processing boundary and
around transport/admission, cancellation at each source boundary, rare OS errors,
partial tails, foreign records, pruning, same-size rewrites, invalid cursor
ordinals, extreme input/output numbers, incompatible adapters and transport frame
limits. Cursor state is private to each reader; no shared checkpoint is written.

Focused coverage of `src/changes.rs` reached 100% lines (392), functions (39),
regions (588) and branches (84). Full repository acceptance is delegated to the
unchanged npm and Bun CI release gates. Their exact-head run and counts are
reported in the PR.

Seven behavioral reverts run in a disposable copy and fail their regression tests:
exclusive resume, prefix integrity, cancellation before checkpoint admission,
canonical field projection, duplicate-event admission, delayed-reply correlation
and UTF-8 filename admission. The fixed checkout is never modified by that harness.

On POSIX, a watchdog joins the detached proof group before the command starts.
It receives termination requests on a private channel and signals its own group.
It also runs the timeout independently of the caller and supervisor. On a normal
timeout it sends `SIGTERM` when it observes the deadline, then waits five seconds
from that signal before sending `SIGKILL`. A failed timeout notice write
triggers immediate `SIGKILL` before any `SIGTERM`. The watchdog stays up through
grace even if the caller or supervisor dies. If the watchdog exits unexpectedly
during grace, the supervisor waits a full grace interval from that exit before
sending `SIGKILL`.

For a normal close, the caller accepts command completion, waits for the
supervisor to drain diagnostics, and sends an explicit release on the command
pipe. The watchdog exits quietly when it accepts that release before the deadline.
The supervisor then reports the command status. Command-pipe EOF or IPC disconnect
before release signals caller loss and triggers group cleanup. If the deadline
has elapsed, cleanup follows the timeout grace. This covers descendants that
closed both diagnostic pipes and avoids signalling a reused group ID. A descendant
that keeps a diagnostic pipe open can exhaust the deadline after the command
exits successfully. Windows signals the spawned command through its child handle.

```sh
cargo +1.90.0 test --locked --lib changes::tests -- --test-threads=2
cargo +1.90.0 test --locked --test changes_contract -- --test-threads=2
cargo +1.90.0 test --locked --bin pm-rust changes_writer_refusals -- --test-threads=2
node scripts/native-adapter-changes-revert.mts
```

The macOS CI fixture correction validates malformed filename bytes directly because
that filesystem rejects creating such names. Linux retains its real invalid-name
file case; all platforms exercise the real-tracker admission error boundary.

CLI unit coverage also decodes successful JSON and TOON pages and checks that an
existing cancellation marker returns the typed refusal without emitting a page.
This covers both admission outcomes through the same dispatch used by the binary.
The process-level non-git contract separately executes missing-workspace and
closed-output-pipe failures in both encodings, covering the executable's error
propagation rather than relying on unit dispatch coverage alone.

## Compact read-table restoration

The pinned 2026.11.11 CLI emits `list_columns`, `null_columns` and
`null_column_index` when the compact table is smaller. Keep those published bytes.
Use the public `pm_rust::parse_toon` reader for read envelopes and single framed
session pages. It restores list cells, nested JSON, absent fields, explicit nulls
and column order before exposing the page. Generic TOON codecs parse the syntax
and retain encoding metadata; they do not implement the pm table protocol.
Restoration preserves the delivered projection and does not invent intentionally
omitted brief fields.

The maintained list-page decoder in `tests/pagination_differential.rs` and the
read-command decoder in `tests/cli_dispatch.rs` use this reader. Session-page
coverage exercises the same API, including the frame delimiter. Item files,
change-stream pages, discovery receipts, mutation refusals and crash-review
reports use their own ordinary TOON encodings and retain their existing codecs.
Round-trip tests cover complete synthetic envelopes, real oracle-backed list
rows with list/all-null columns, nested sparse tables and framed session pages.


Restoration follows only object-member envelope paths from the page root, matching
`toon_output::render`. Every array is an opaque boundary: expanded item records,
restored records and decoded JSON cells retain all their user-defined fields.
Envelope `<field>_encoding` siblings remain reserved for producer table controls;
item fields such as `labels_encoding`, `list_columns`, `null_columns` and
`x_encoding` are never interpreted as instructions. No escaping or published
wire-byte change is needed.
