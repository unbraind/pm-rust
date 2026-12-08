import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, relative } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { assertionFailureDiagnostic } from './context-proof-diagnostics.mts';
import { windowsJob } from './context-windows-job.mts';
import { absentLink, assertNamedTests, cargoConfigurationArgs, copyWorkingTree, proofOracleEnvironment, supportedProofs, verifyMutation } from './context-revert-helpers.mts';

test('review154 mutation proof rejects a named fixture failure', () => {
  const outcome = { status: 101, stdout: 'test selected ... FAILED\nfixture creation failed', stderr: '' };
  assert.throws(() => assertNamedTests(outcome, ['selected'], true, false, 'revision-specific invariant'), /Missing mutation diagnostic/, 'review154: unrelated fixture failures must not certify a mutation');
  assertNamedTests({ ...outcome, stdout: outcome.stdout + '\nrevision-specific invariant' }, ['selected'], true, false, 'revision-specific invariant');
});

test('review154 proof copy rejects cycles and reports link resolution errors', { skip: process.platform === 'win32' }, () => {
  const root = mkdtempSync(join(tmpdir(), 'pm-review154-links-'));
  try {
    const source = join(root, 'source'); mkdirSync(source);
    assert.equal(spawnSync('git', ['init', '--quiet'], { cwd: source }).status, 0);
    writeFileSync(join(source, 'kept'), 'kept');
    symlinkSync('.', join(source, 'alias'));
    assert.throws(() => copyWorkingTree(source, join(root, 'copy')), /ancestor directory symlink cycle/, 'review154: never descend into an ancestor alias');
    rmSync(join(source, 'alias'));
    symlinkSync('cycle', join(source, 'cycle'));
    assert.throws(() => absentLink(join(source, 'cycle')), /ELOOP/, 'review154: cyclic links are errors rather than absent fixtures');
    rmSync(join(source, 'cycle'));
    symlinkSync('missing', join(source, 'dangling'));
    assert.equal(absentLink(join(source, 'dangling')), true);
    copyWorkingTree(source, join(root, 'copy-good'));
    assert.equal(readFileSync(join(root, 'copy-good/kept'), 'utf8'), 'kept');
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('proof copy keeps files from a checkout under a node_modules ancestor', () => {
  const root = mkdtempSync(join(tmpdir(), 'pm-rust-proof-copy-'));
  try {
    const source = join(root, 'node_modules', 'checkout');
    const nested = join(source, 'vendor', 'node_modules');
    mkdirSync(nested, { recursive: true });
    assert.equal(spawnSync('git', ['init', '--quiet'], { cwd: source }).status, 0);
    writeFileSync(join(source, 'kept'), 'source');
    writeFileSync(join(nested, 'dependency'), 'excluded dependency');
    const copy = join(root, 'copy');
    copyWorkingTree(source, copy);
    assert.ok(existsSync(join(copy, 'kept')), 'checkout ancestors do not participate in exclusion');
    assert.equal(readFileSync(join(copy, 'kept'), 'utf8'), 'source');
    assert.ok(!existsSync(join(copy, 'vendor', 'node_modules')));
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('review154 dangling proof skips identify symlink coverage', () => {
  const receipts: string[] = [];
  supportedProofs([{ name: 'dangling links: runner', test: 'copy contract', unixOnly: true }], undefined, 'win32', message => receipts.push(message));
  assert.match(receipts[0], /symlink proof requires a Unix host/, 'review154: dangling proof kind');
});

test('review154 Cargo configuration preserves source-relative references', () => {
  const root = mkdtempSync(join(tmpdir(), 'pm-review154-cargo-'));
  try {
    mkdirSync(join(root, 'source/.cargo'), { recursive: true });
    const config = join(root, 'source/.cargo/config.toml');
    writeFileSync(config, '[env]\nREVIEW154_LOCATION = { value = "toolchain-assets", relative = true }\n');
    assert.deepEqual(cargoConfigurationArgs(join(root, 'source')).slice(-2), ['--config', config], 'review154: preserve the original Cargo configuration location');
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('review154 legacy proofs require the selected assertion location', () => {
  const root = mkdtempSync(join(tmpdir(), 'pm-review154-diagnostic-'));
  try {
    mkdirSync(join(root, 'tests'));
    writeFileSync(join(root, 'tests/corpus.rs'), 'fn fixture() { assert!(false); }\nfn selected() {\n    assert!(true); fixture();\n    assert_eq!(/* proof-behavior */ 1, 2);\n}\n');
    const diagnostic = assertionFailureDiagnostic(root, ['module::selected']);
    assert.equal(diagnostic.test("thread selected panicked at tests/corpus.rs:1:16:\nassertion failed"), false, 'review154: fixture assertions cannot certify selected regression');
    assert.equal(diagnostic.test("thread selected panicked at tests/corpus.rs:3:5:\nassertion failed"), false, 'review154: inline fixture assertions cannot certify selected regression');
    assert.equal(diagnostic.test("thread selected panicked at tests/corpus.rs:4:5:\nassertion failed"), true, 'review154: direct selected assertion is required');
    writeFileSync(join(root, 'tests/projected.rs'), 'fn compare() { assert_eq!(/* proof-behavior */ 1, 2); }\nfn projected() { compare(); }\nfn unrelated() { assert!(/* proof-behavior */ true); }\n');
    assert.equal(assertionFailureDiagnostic(root, ['projected']).test('thread projected panicked at tests/projected.rs:1:16:'), true);
    assert.equal(assertionFailureDiagnostic(root, ['unrelated']).test('thread unrelated panicked at tests/projected.rs:1:16:'), false);
    const sameLine = 'fn same_line() { assert!(true); assert_eq!(/* proof-behavior */ 1, 2); }';
    writeFileSync(join(root, 'tests/same.rs'), sameLine);
    const same = assertionFailureDiagnostic(root, ['same_line']);
    assert.equal(same.test('thread same_line panicked at tests/same.rs:1:' + (sameLine.indexOf('assert!') + 1) + ':'), false, 'review154: same-line fixture assertions cannot certify selected regression');
    assert.equal(same.test('thread same_line panicked at tests/same.rs:1:' + (sameLine.indexOf('assert_eq!') + 1) + ':'), true);
    assert.equal(same.test('thread same_line panicked at tests/same.rs:1:' + ((sameLine.indexOf('assert_eq!') + 1) * 10) + ':'), false, 'review154: column prefixes cannot stand in for declared assertion spans');
    writeFileSync(join(root, 'tests/corpus.test.mts'), "test('selected behavior', { timeout: 1000 }, () => {\n fixture(); assert.ok(true);\n assert.equal(/* proof-behavior */ 1, 2);\n});\n");
    const node = assertionFailureDiagnostic(root, ['selected behavior'], true);
    assert.equal(node.test('stack: |-\n    fixture (file:///package/tests/corpus.test.mts:1:1)\n    TestContext (file:///package/tests/corpus.test.mts:3:2)'), false, 'review154: first failing frame must be the selected assertion');
    assert.equal(node.test('stack: |-\n    TestContext (file:///package/tests/corpus.test.mts:3:2)'), true);
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('wire proof finds the marked stdout comparison in the selected Rust test', () => {
  const root = fileURLToPath(new URL('../', import.meta.url));
  assert.doesNotThrow(() => assertionFailureDiagnostic(root, ['core_context_intents_match_published_wire']));
});

test('behavioral mutation awaits passing controls and restores bytes after failures', async () => {
  const steps: string[] = [];
  const check = async (reverted: boolean): Promise<void> => {
    await Promise.resolve();
    steps.push(reverted ? 'failure' : 'control');
  };
  const mutate = (): void => { steps.push('mutate'); };
  const restore = (): void => { steps.push('restore'); };
  await verifyMutation(check, mutate, restore);
  assert.deepEqual(steps, ['control', 'mutate', 'failure', 'restore', 'control']);
  steps.length = 0;
  await assert.rejects(verifyMutation(async () => { throw Error('control failed'); }, mutate, restore), /control failed/);
  assert.deepEqual(steps, []);
  await assert.rejects(verifyMutation(async reverted => {
    if (reverted) throw Error('unexpected pass');
  }, mutate, restore), /unexpected pass/);
  assert.deepEqual(steps, ['mutate', 'restore']);
});

test('context proof resolves the configured oracle and interpreter from the source directory', () => {
  const root = mkdtempSync(join(tmpdir(), 'pm-rust-proof-oracle-'));
  try {
    const oracle = join(root, 'custom oracle');
    const entry = join(oracle, 'dist/cli.js');
    mkdirSync(join(oracle, 'dist'), { recursive: true });
    mkdirSync(join(root, 'tests/oracle'), { recursive: true });
    writeFileSync(join(root, 'tests/oracle/package.json'), '{"dependencies":{"@unbrained/pm-cli":"1.0.0"}}');
    writeFileSync(join(oracle, 'package.json'), '{"version":"1.0.0"}');
    writeFileSync(entry, '');
    for (const override of [oracle, entry]) {
      const result = proofOracleEnvironment(root, {
        PM_NODE_CLI: relative(root, override), PM_NODE_INTERPRETER: './custom interpreter/node',
      });
      assert.equal(result.PM_NODE_CLI, oracle);
      assert.equal(result.PM_NODE_INTERPRETER, join(root, 'custom interpreter/node'));
    }
    assert.equal(proofOracleEnvironment(root, { PM_NODE_CLI: oracle, PM_NODE_INTERPRETER: 'bun' }).PM_NODE_INTERPRETER, 'bun');
    writeFileSync(join(oracle, 'package.json'), '{"version":"2.0.0"}');
    assert.throws(() => proofOracleEnvironment(root, { PM_NODE_CLI: oracle }), /pinned CLI version/);
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('feature proof reports a missing oracle before attempting to copy the source', () => {
  const root = mkdtempSync(join(tmpdir(), 'pm-rust-proof-preflight-'));
  try {
    mkdirSync(join(root, 'tests/oracle'), { recursive: true });
    writeFileSync(join(root, 'tests/oracle/package.json'), '{"dependencies":{"@unbrained/pm-cli":"1.0.0"}}');
    // This directory is not a git worktree: attempting a source copy first fails differently.
    const output = spawnSync(process.execPath, [fileURLToPath(new URL('./context-feature-revert.mts', import.meta.url)), 'wire'], {
      cwd: root, encoding: 'utf8', timeout: 15_000,
      env: { ...process.env, PM_NODE_CLI: 'missing-oracle', PM_TELEMETRY_DISABLED: '1', PM_SENTRY_DISABLED: '1' },
    });
    assert.ifError(output.error);
    assert.equal(output.status, 1);
    assert.match(output.stderr, /Missing selected oracle dependencies/);
    assert.doesNotMatch(output.stderr, /Cannot enumerate package source/);
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('feature proof runner invokes the shared mutation verifier', () => {
  const fixture = mkdtempSync(join(tmpdir(), 'pm-rust-proof-verifier-'));
  try {
    const source = join(fixture, 'source');
    mkdirSync(source);
    // Unix restores the physical cwd in the child, even when cwd was an alias
    // (as on macOS, where the system temporary directory can be aliased).
    const root = process.platform === 'win32' ? source : join(fixture, 'checkout alias');
    if (root !== source) symlinkSync(source, root, 'dir');
    const expectedRoot = process.platform === 'win32' ? root : realpathSync(root);
    const intent = join(root, 'src/orientation_context');
    const oracle = join(root, 'custom oracle');
    const interpreter = join(root, 'custom interpreter/node');
    mkdirSync(intent, { recursive: true });
    mkdirSync(join(oracle, 'dist'), { recursive: true });
    mkdirSync(join(root, 'tests/oracle'), { recursive: true });
    assert.equal(spawnSync('git', ['init', '--quiet'], { cwd: root }).status, 0);
    writeFileSync(join(oracle, 'dist/cli.js'), '');
    writeFileSync(join(root, 'tests/oracle/package.json'), '{"dependencies":{"@unbrained/pm-cli":"1.0.0"}}');
    writeFileSync(join(oracle, 'package.json'), '{"version":"1.0.0"}');
    writeFileSync(join(intent, 'intent.rs'), [
      'struct Declaration { overhead: usize }',
      'const DECLARATION: Declaration = Declaration { overhead: 1200, };',
      'fn core_intent_boundaries_and_budget_receipts() { assert!(/* proof-behavior */ true); }',
    ].join('\n'));
    const hook = join(root, 'verifier.mjs');
    const helper = new URL('./context-revert-helpers.mts', import.meta.url).href;
    const owner = new URL('./context-proof-process.mts', import.meta.url).href;
    const substitute = [
      'export * from ' + JSON.stringify(helper + '?original') + ';',
      "export async function verifyMutation(check) { await check(false); throw Error('fixture reached shared mutation verifier'); }",
    ].join('\n');
    const observe = [
      "import assert from 'node:assert/strict';",
      'export async function runContextProof(_command, _args, options) {',
      `  assert.equal(options.env.PM_NODE_CLI, ${JSON.stringify(join(expectedRoot, relative(root, oracle)))});`,
      `  assert.equal(options.env.PM_NODE_INTERPRETER, ${JSON.stringify(join(expectedRoot, relative(root, interpreter)))});`,
      `  assert.notEqual(options.cwd, ${JSON.stringify(expectedRoot)});`,
      '  return { drained: true, status: 0, stdout: "test orientation_context::intent::tests::core_intent_boundaries_and_budget_receipts ... ok", stderr: "" };',
      '}',
    ].join('\n');
    writeFileSync(hook, [
      "import { registerHooks } from 'node:module';",
      'registerHooks({ load(url, context, next) {',
      '  if (url === ' + JSON.stringify(owner) + ') return { format: \"module\", shortCircuit: true, source: ' + JSON.stringify(observe) + ' };',
      '  if (url !== ' + JSON.stringify(helper) + ') return next(url, context);',
      "  return { format: 'module', shortCircuit: true, source: " + JSON.stringify(substitute) + ' };',
      '} });',
    ].join('\n'));
    const output = spawnSync(process.execPath, [
      '--import', pathToFileURL(hook).href,
      fileURLToPath(new URL('./context-feature-revert.mts', import.meta.url)), 'defaults',
    ], {
      cwd: root, encoding: 'utf8', timeout: 30_000,
      env: {
        ...process.env, TMPDIR: fixture, TEMP: fixture, TMP: fixture,
        PM_NODE_CLI: relative(root, oracle), PM_NODE_INTERPRETER: relative(root, interpreter),
        PM_TELEMETRY_DISABLED: '1', PM_SENTRY_DISABLED: '1',
      },
    });
    assert.ifError(output.error);
    assert.equal(output.status, 1, output.stderr);
    assert.match(output.stderr, /fixture reached shared mutation verifier/);
  } finally { rmSync(fixture, { recursive: true, force: true }); }
});

test('Windows proof jobs preserve argv and attest that the job drained', {
  skip: process.platform !== 'win32',
}, () => {
  const values = ['', 'with space', 'trailing\\', 'embedded"quote', 'α', '--path'];
  const marker = 'pm-rust-test-job-' + process.pid;
  const invocation = windowsJob(process.execPath, [
    '-e', 'console.log(JSON.stringify(process.argv.slice(1)));', '--', ...values,
  ], marker);
  const output = spawnSync(invocation.command, invocation.args, { encoding: 'utf8', timeout: 30_000 });
  assert.ifError(output.error);
  assert.equal(output.status, 0, output.stderr);
  assert.deepEqual(JSON.parse(output.stdout), values);
  assert.equal(output.stderr, marker);
});

test('real-copy replay rejects a divergent native intent before timing', () => {
  const root = mkdtempSync(join(tmpdir(), 'pm-rust-context-intent-copy-'));
  try {
    mkdirSync(join(root, '.agents/pm'), { recursive: true });
    writeFileSync(join(root, '.agents/pm/settings.json'), '{}');
    writeFileSync(join(root, '.pm-rust-read-copy'), 'synthetic fixture');
    const driver = join(root, 'driver.mjs');
    const shim = join(root, 'fixture.mjs');
    writeFileSync(driver, 'synthetic driver');
    const pin = JSON.parse(readFileSync(new URL('../tests/oracle/package.json', import.meta.url), 'utf8')).dependencies['@unbrained/pm-cli'];
    writeFileSync(shim, [
      "import cp from 'node:child_process';",
      "import { syncBuiltinESMExports } from 'node:module';",
      `const driver = ${JSON.stringify(driver)};`,
      `const pin = ${JSON.stringify(pin)};`,
      "cp.spawnSync = (_, args) => {",
      "  const oracle = args[0] === driver;",
      "  const argv = oracle ? args.slice(1) : args;",
      "  const stdout = argv[0] === '--version' ? pin + '\\n' : argv[0] === 'list'",
      "    ? JSON.stringify({items:[{id:'a',parent:'b'},{id:'b'}]})",
      "    : argv[0] === 'deps' ? JSON.stringify({context:{meta:{}}})",
      "    : argv.includes('--for') && !oracle ? '{\"mismatch\":true}' : '{}';",
      "  return { status: 0, stdout: Buffer.from(stdout), stderr: Buffer.alloc(0) };",
      "};",
      "syncBuiltinESMExports();",
    ].join('\n'));
    const output = join(root, 'receipt.json');
    const result = spawnSync(process.execPath, [
      '--import', pathToFileURL(shim).href, fileURLToPath(new URL('./context-real.mts', import.meta.url)),
      '--copy', root, '--driver', driver, '--binary', process.execPath, '--samples', '1', '--output', output,
    ], {
      encoding: 'utf8', timeout: 15_000,
      env: { ...process.env, PM_TELEMETRY_DISABLED: '1', PM_SENTRY_DISABLED: '1' },
    });
    assert.ifError(result.error);
    assert.equal(result.status, 1, result.stderr);
    assert.match(result.stderr, /Intent parity failed: context --for orient/);
    assert.ok(!existsSync(output));
  } finally { rmSync(root, { recursive: true, force: true }); }
});
