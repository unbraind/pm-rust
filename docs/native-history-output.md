# Native history read contract

Oracle 2026.12.20. The command inventory comes from `history --help --json` and the history entry in `contracts`. The scoped `contracts --command history --full --json` also lists the legacy `--id` alias.

| Option | Value classes and combinations | Decision |
| --- | --- | --- |
| Item ID | Exact ID, short ID, current case-insensitive lookup, retained renamed/deleted stream, missing ID, unsafe filename | Native lookup or typed diagnostic |
| `--id <item-id>` | Legacy alias advertised by scoped contracts | Typed refusal. Use the positional ID. |
| None, `--compact` | Newest first with original line index, total, selected count, order and limit | Native |
| `--full`, `--provenance` | Raw patch rows oldest first, or patch-free provenance newest first. Projection flags are exclusive | Native or usage refusal |
| `--order` | Exact `oldest_first` and `newest_first`; the last occurrence wins | Native or usage refusal |
| `--limit` | JavaScript Number conversion, floor, finite nonnegative numbers including zero, radix values, whitespace and very large values; last value wins | Native or usage refusal |
| `--harness`, `--agent-instance` | Repeatable and comma-separated, trimmed, empty tokens ignored, exact values | Native |
| `--provenance-filter` | Repeatable CSV predicates; trimmed, case-insensitive dimension names and exact values; OR within a dimension, AND across dimensions | Native or typed predicate refusal |
| `--provenance-summary` | Completeness over the filtered stream before limit | Native |
| `--diff`, `--field` | Replay before/after fields; exact field spelling including spaces and empty values; last field wins | Native for admitted patches, typed refusal for unsupported shapes |
| `--verify`, `--strict-exit`, `--fail-on-warn` | Verify complete stream before filtering and limiting; strict exit requires verification | Native for admitted streams, typed refusal for unsupported verification modes |
| `--json`, `--format`, `--output-format` | Configured default or TOON, explicit JSON or TOON; command format trims and folds case | Native for admitted encodings, usage refusal for conflicting or invalid encoding |
| `--pm-path`, `--path` | Bootstrap path aliases, explicit lexical cursor root or working-directory discovery | Native |
| `--lean`, `--token-accounting`, `--output-include`, `--output-limit`, `--output-budget`, `--output-session`, `--output-cursor`, `--output-row-contract` | Host output controls | Typed refusal pending certification |
| `--quiet`, `--no-changed-fields`, `--full-changed-fields`, `--id-only`, `--no-extensions`, `--no-pager`, `--profile`, `--author` | Inherited host controls | Typed refusal pending certification |
| `-h`, `--help` | Native parser discovery | Native help |
| History subcommands | Activity, attest, acknowledge, compact, events, redact, repair and restore | Separate surfaces outside item-history output |

The native read leaves a missing stream absent even when the oracle's configured policy materializes an empty stream. Strict missing-stream mode preserves the oracle's refusal.

History projections report the selected count and the population before limiting.
Compact and provenance output retain stream indices or version addresses even
when filtering skips rows. Field diffs replay skipped prefixes. Strict integrity
status covers the entire retained stream.

The default response ceiling can emit a continuation receipt. The inherited
continuation controls remain typed refusals on the native history command.

## Verification

The seeded differential uses `0x7d9020261220aae1` for 64 combinations and
runs 41 explicit cases against the pinned CLI. It compares stdout, stderr and
status against synthetic retained, redacted, deleted, damaged and empty streams.
The workspace-boundary tests also exercise stored output defaults, a missing
stream that the published policy materializes, and scoped native refusals.

The removal proof observed independent failures for bypassing the provenance
filter, replaying only selected diff entries, and hashing the canonical root
for an explicitly symlinked path. The restored control passed.

Targeted Linux LLVM runs covered all 1,184 changed source regions and all 150
changed branches using the best compiled copies. The Windows GNU and macOS
targets also passed compile checks.
