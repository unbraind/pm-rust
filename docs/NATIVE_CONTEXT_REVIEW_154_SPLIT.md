# Native context review evidence after the split

[PR #154](https://github.com/unbraind/pm-rust/pull/154) holds the historical
implementation and review discussion. The split uses the shared published oracle
from current main and retains its lifecycle, diagnostic and release gates.

| Review contract | Evidence in the split |
| --- | --- |
| Validate stored settings before schema overlays and preserve the original SDK error type | Settings and native context tests cover fallback, external schemas and typed refusals. |
| Check delivered JSON and TOON budgets, preserving declared and omitted receipt semantics | Read-output and context tests inspect output as delivered. |
| Reserve required root evidence, retain matching scope and bound recovery work | Packet tests cover root-edge priority, continuation, retries and cumulative byte caps. |
| Preserve authoritative settings and tie the benchmark receipt to the tested driver | Real-copy tests cover version-probe writes and changes to the measured driver. |
| Preserve raw path bytes, userinfo redaction and argument roles | Context CLI unit and differential tests cover text and JSON boundaries. |
| Require test-specific behavioral failure in a disposable proof | The feature runner requires a passing control, the selected failing assertion and a passing restored control. |

`just context-feature-revert-proof --list` lists the selectable mutations.
Run `just context-feature-revert-proof defaults` to verify the default row ceiling. The runner uses main's private watchdog on POSIX and a named kernel
job on Windows. The pinned oracle installation is required before scratch setup.
Each selected mutation runs two Cargo build and test workers.

The two pinned-contract follow-ups remain repeated-section diagnostic/retry
selection and summary omission of relationship traversal bounds.
The calendar, workspace-memory and canonical output continuation boundaries are
documented in [Native context intents](NATIVE_CONTEXT_INTENTS.md).

The [original review](https://github.com/unbraind/pm-rust/blob/c88846fa863124fba2fcbcee4627491baf1d337b/docs/NATIVE_CONTEXT_REVIEW_154.md),
[November 14 decisions](https://github.com/unbraind/pm-rust/blob/c88846fa863124fba2fcbcee4627491baf1d337b/docs/NATIVE_CONTEXT_REVIEW_154_2026_11_14.md)
and [November 16 continuation](https://github.com/unbraind/pm-rust/blob/c88846fa863124fba2fcbcee4627491baf1d337b/docs/NATIVE_CONTEXT_REVIEW_154_2026_11_16.md)
retain the full thread-by-thread history.

The [historical benchmark fixture](benchmarks/native-context-intents-2026-11-06.json)
records earlier measurements using pm 2026.11.5. Its measured source revision is
unknown. Use the exact pushed heads for split CI and performance evidence.

## Split follow-up decisions

The settings, relationship, context, provenance and proof slices are tracked in
[#231](https://github.com/unbraind/pm-rust/pull/231),
[#233](https://github.com/unbraind/pm-rust/pull/233),
[#234](https://github.com/unbraind/pm-rust/pull/234),
[#232](https://github.com/unbraind/pm-rust/pull/232) and
[#235](https://github.com/unbraind/pm-rust/pull/235).

- A non-object context setting refuses before opening schema sidecars and carries
  the native refusal code. A malformed supplied field on an otherwise supported
  settings document uses the fallback warning.
- The context parser projects credentials and scope before rendering the early
  path-value refusal. The process regression checks JSON and text.
- Unreadable-item warnings count toward the effective intent ceiling. The
  handoff regression covers omission at the declared ceiling and delivered
  warnings at a larger ceiling.
- An infeasible terminal list triage response retains its intent recovery
  receipt and reports the requested budget as infeasible. The no-oracle
  regression compares the receipt in both encodings.
- The context flag boundary tests retain explicit refusals for deferred
  controls. The current oracle differential covers the supported intent,
  section and activity controls.
