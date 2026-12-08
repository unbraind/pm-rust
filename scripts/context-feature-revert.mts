/** Run one named context mutation in a disposable copy using the existing proof supervisor. */
import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { assertionFailureDiagnostic } from './context-proof-diagnostics.mts';
import { assertNamedTests, copyWorkingTree, proofCargoArgs, proofOracleEnvironment, supportedProofs, verifyMutation } from './context-revert-helpers.mts';
import { runContextProof } from './context-proof-process.mts';

interface Proof {
  path: string;
  before: string;
  after: string;
  target: string[];
  test: string;
}

const proofs = {
  defaults: {
    path: 'src/orientation_context/intent.rs',
    before: 'overhead: 1200,',
    after: 'overhead: 1800,',
    target: ['--lib'],
    test: 'orientation_context::intent::tests::core_intent_boundaries_and_budget_receipts',
  },
  wire: {
    path: 'src/orientation_context/intent.rs',
    before: 'sections: &["activity", "progress", "blockers"],',
    after: 'sections: &["activity", "blockers", "progress"],',
    target: ['--test', 'orientation_differential'],
    test: 'core_context_intents_match_published_wire',
  },
  'legacy-validation': {
    path: 'src/settings.rs',
    before: 'if fields.get("kind").is_some_and(|kind| kind == "object") {',
    after: 'if !fields.get("kind").is_some_and(|kind| kind == "not-a-shape") {',
    target: ['--lib'],
    test: 'settings::tests::legacy_schema_field_required_retains_its_boolean_rule',
  },
} satisfies Record<string, Proof>;

const selected = process.argv[2];
const list = selected === '--list';
const candidates = Object.entries(proofs)
  .filter(([name]) => list || name === selected)
  .map(([name, proof]) => ({ name, ...proof }));
const admitted = supportedProofs(candidates, list ? undefined : selected);
if (list) {
  for (const proof of admitted) console.log(proof.name);
} else {
  const [proof] = admitted;
  assert.ok(proof && process.argv.length === 3,
    'Select one proof with node scripts/context-feature-revert.mts <name>. Use --list to list proofs.');
  await runProof(proof, proof.name);
}

/** Prove the release contract before mutation, during mutation and after byte restoration. */
async function runProof(proof: Proof, name: string): Promise<void> {
  const source = resolve('.');
  const env = proofOracleEnvironment(source, process.env);
  const scratch = mkdtempSync(join(tmpdir(), 'pm-rust-context-proof-'));
  let cleanupSafe = true;
  let interrupted = false;
  try {
    copyWorkingTree(source, scratch);
    const path = join(scratch, proof.path);
    const fixed = readFileSync(path, 'utf8');
    assert.equal(fixed.split(proof.before).length - 1, 1, 'Expected one source mutation anchor');
    const diagnostic = assertionFailureDiagnostic(scratch, [proof.test]);
    await verifyMutation(
      check,
      () => writeFileSync(path, fixed.replace(proof.before, proof.after)),
      () => { if (cleanupSafe) writeFileSync(path, fixed); },
    );
    console.log(JSON.stringify({ proof: name, test: proof.test, states: ['passed', 'expected assertion failure', 'restored pass'] }));

    async function check(reverted: boolean): Promise<void> {
      const args = [...proofCargoArgs(scratch), 'test', '-j', '2', '--locked', ...proof.target, proof.test, '--', '--exact', '--test-threads=2'];
      const controller = new AbortController();
      /** Interrupt only this invocation and let its bounded owner drain. */
      const stop = (): void => {
        interrupted = true;
        controller.abort();
      };
      process.on('SIGINT', stop);
      process.on('SIGTERM', stop);
      try {
        cleanupSafe = false;
        const result = await runContextProof('cargo', args, {
          cwd: scratch,
          env: {
            ...env,
            CARGO_TARGET_DIR: join(scratch, 'target'),
            PM_RUST_REQUIRE_PUBLISHED_CLI: '1',
            PM_TELEMETRY_DISABLED: '1',
            PM_SENTRY_DISABLED: '1',
          },
        }, { interrupt: controller.signal });
        cleanupSafe = result.drained;
        assert.ok(!interrupted, 'Context proof interrupted');
        assertNamedTests(result, [proof.test], reverted, false, diagnostic);
      } finally {
        process.off('SIGINT', stop);
        process.off('SIGTERM', stop);
      }
    }
  } finally {
    if (cleanupSafe) rmSync(scratch, { recursive: true, force: true });
    else console.error('Proof scratch retained because descendant termination was not verified');
  }
}
