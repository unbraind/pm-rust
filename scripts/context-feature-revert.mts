/** Run one named context mutation in a disposable copy using the existing proof supervisor. */
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { existsSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { assertionFailureDiagnostic } from './context-proof-diagnostics.mts';
import { assertNamedTests, copyWorkingTree, proofCargoArgs, supportedProofs, verifyMutation } from './context-revert-helpers.mts';
import { windowsJob, windowsJobStop } from './context-windows-job.mts';
import { collectProof, signalProof, spawnProof } from './native-adapter-proof-process.mts';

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
  const modules = join(source, 'tests/oracle/node_modules');
  assert.ok(existsSync(join(modules, '@unbrained/pm-cli/dist/cli.js')),
    'Missing oracle dependencies; run just oracle-install');
  const scratch = mkdtempSync(join(tmpdir(), 'pm-rust-context-proof-'));
  let cleanupSafe = true;
  let interrupted = false;
  try {
    copyWorkingTree(source, scratch);
    symlinkSync(modules, join(scratch, 'tests/oracle/node_modules'), 'junction');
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
      const marker = `pm-rust-context-proof-${randomUUID()}`;
      const windows = process.platform === 'win32';
      const invocation = windows ? windowsJob('cargo', args, marker) : { command: 'cargo', args };
      const child = spawnProof(invocation.command, invocation.args, {
        cwd: scratch,
        env: {
          ...process.env,
          CARGO_TARGET_DIR: join(scratch, 'target'),
          PM_RUST_REQUIRE_PUBLISHED_CLI: '1',
          PM_TELEMETRY_DISABLED: '1',
          PM_SENTRY_DISABLED: '1',
        },
      });
      const stop = (): void => {
        interrupted = true;
        signalProof(child, 'SIGKILL');
      };
      process.on('SIGINT', stop);
      process.on('SIGTERM', stop);
      try {
        const result = await collectProof(child, 600_000);
        if (windows && !result.stderr.includes(marker)) {
          const terminate = windowsJobStop(marker);
          const stopped = spawnSync(terminate.command, terminate.args, { timeout: 12_000, encoding: 'utf8' });
          cleanupSafe = !stopped.error && stopped.status === 0;
          assert.ok(cleanupSafe, `Could not prove Windows job termination: ${stopped.error?.message ?? stopped.stderr}`);
        }
        if (!windows && result.status === null) cleanupSafe = false;
        assert.ok(!interrupted, 'Context proof interrupted');
        assertNamedTests({ ...result, stderr: result.stderr.replace(marker, '') }, [proof.test], reverted, false, diagnostic);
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
