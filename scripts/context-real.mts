import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { readFileSync, rmSync, writeFileSync, existsSync } from 'node:fs';
import { resolve, join } from 'node:path';
import { performance } from 'node:perf_hooks';
import { argument, authoritative, benchmarkPreflight, relationshipRoots } from './context-real-helpers.mts';

const root = resolve(argument('--copy'));
const driver = resolve(argument('--driver'));
const binary = resolve(argument('--binary'));
const sampleCount = Number(argument('--samples'));
if (!Number.isSafeInteger(sampleCount) || sampleCount < 1) throw new Error('Samples must be a positive safe integer');
const output = resolve(argument('--output'));
if (!existsSync(join(root, '.pm-rust-read-copy'))) throw new Error('Only a marked scratch tracker copy is accepted');
const digest = (file: string): string => createHash('sha256').update(readFileSync(file)).digest('hex');
const binaryHash = digest(binary);
const driverHash = digest(driver);
const clock = '2026-10-19T12:00:00.000Z';
const home = join(root, 'synthetic-home');
const environment = {
  PATH: process.env.PATH, HOME: home, USERPROFILE: home,
  PM_AUTHOR: 'conformance-agent', PM_CONTEXT_USAGE_DISABLED: '1',
  PM_TELEMETRY_DISABLED: '1', PM_SENTRY_DISABLED: '1', PM_TELEMETRY_SOURCE_CONTEXT: 'test',
  DO_NOT_TRACK: '1', FIXED_CLOCK: clock,
};

/** Run one fresh process; private output remains exclusively in the marked copy. */
function run(runtime: 'native' | 'oracle', args: string[]): { bytes: Buffer; ms: number; status: number } {
  const started = performance.now();
  const result = spawnSync(runtime === 'native' ? binary : process.execPath,
    runtime === 'native' ? [...args, ...(args[0] === 'context' ? ['--timestamp', clock] : [])] : [driver, ...args],
    { cwd: root, env: environment, maxBuffer: 64 * 1024 * 1024, timeout: args[0] === '--version' ? 30_000 : undefined });
  const ms = performance.now() - started;
  if (result.error) throw new Error(`${runtime} process failed: ${result.error.message}`);
  if (result.signal || result.status === null) throw new Error(`${runtime} process terminated without an exit code (${result.signal ?? 'unknown signal'})`);
  return { bytes: Buffer.concat([result.stdout, Buffer.from('\0'), result.stderr]), ms, status: result.status };
}

const tracker = join(root, '.agents/pm');
const before = authoritative(tracker);

/** Verify the measured programs and authoritative data prior to publishing any evidence. */
function verifyInputs(): void {
  if (digest(binary) !== binaryHash) throw new Error('Native binary changed during the run');
  if (digest(driver) !== driverHash) throw new Error('Oracle driver changed during the run');
  const current = authoritative(tracker);
  if (before.size !== current.size || [...before].some(([key, hash]) => current.get(key) !== hash)) {
    throw new Error('Authoritative copy changed');
  }
}

const pin: string = JSON.parse(readFileSync(new URL('../tests/oracle/package.json', import.meta.url), 'utf8')).dependencies['@unbrained/pm-cli'];
const version = run('oracle', ['--version']);
const streams = version.bytes.toString().split('\0');
if (version.status !== 0 || streams.length !== 2 || streams[1] !== '' || streams[0].trim() !== pin) {
  throw new Error('Real-copy driver must report the pinned oracle version');
}
verifyInputs();
let comparisons = 0;
rmSync(join(tracker, 'runtime'), { recursive: true, force: true });
// Read decoded metadata so plain external namespaces cannot masquerade as local links.
const inventory = run('oracle', ['list', '--all', '--full', '--json', '--output-budget', 'unbounded', '--output-limit', 'unbounded']);
if (inventory.status !== 0) throw new Error('Cannot read packet root inventory');
const decoded: { items: Record<string, unknown>[] } = JSON.parse(inventory.bytes.toString().split('\0')[0]);
const roots = relationshipRoots(decoded.items);
if (roots.size === 0) throw new Error('The real-copy packet matrix needs relationship-bearing roots');
let packetComparisons = 0;
for (const id of roots) {
  for (const controls of [[], ['--summary'], ['--node-limit', '1'], ['--direction', 'incoming'], ['--token-budget', '800']]) {
    for (const format of [[], ['--json']]) {
      const args = ['deps', id, '--format', 'context', ...controls, ...format];
      const oracle = run('oracle', args);
      const native = run('native', args);
      if (oracle.status !== native.status || !oracle.bytes.equals(native.bytes)) {
        writeFileSync(join(root, 'oracle-output.private'), oracle.bytes);
        writeFileSync(join(root, 'native-output.private'), native.bytes);
        throw new Error(`Real-copy packet parity failed at comparison ${packetComparisons + 1}`);
      }
      comparisons += 1;
      packetComparisons += 1;
    }
  }
  let cursor: string | undefined;
  for (let page = 0; page < 3; page += 1) {
    const args = ['deps', id, '--format', 'context', '--node-limit', '1', '--json', ...(cursor ? ['--cursor', cursor] : [])];
    const oracle = run('oracle', args);
    const native = run('native', args);
    if (oracle.status !== native.status || !oracle.bytes.equals(native.bytes)) throw new Error('Real-copy packet continuation parity failed');
    comparisons += 1;
    packetComparisons += 1;
    if (oracle.status !== 0) break;
    const parsed: { context: { meta: { nextCursor?: string } } } = JSON.parse(oracle.bytes.toString().split('\0')[0]);
    cursor = parsed.context.meta.nextCursor;
    if (!cursor) break;
  }
}

console.log(JSON.stringify({ phase: 'packet-parity', comparisons, packet_comparisons: packetComparisons }));

const cases = [
  [], ['--limit', '0'], ['--limit', '1'], ['--limit', '10'],
  ['--limit', '3', '--token-budget', '100'], ['--token-budget', '256'],
];
for (const depth of [[], ['--depth', 'deep']]) {
  for (const controls of cases) {
    for (const format of [[], ['--json']]) {
      const args = ['context', ...depth, ...controls, ...format];
      const oracle = run('oracle', args);
      const native = run('native', args);
      comparisons += 1;
      if (oracle.status !== native.status || !oracle.bytes.equals(native.bytes)) {
        writeFileSync(join(root, 'oracle-output.private'), oracle.bytes);
        writeFileSync(join(root, 'native-output.private'), native.bytes);
        throw new Error(`Parity failed: ${args.join(' ')} (private diagnostics retained in copy)`);
      }
    }
  }
  let cursor: string | undefined;
  for (let page = 0; page < 3; page += 1) {
    const args = ['context', ...depth, '--limit', '3', '--json', ...(cursor ? ['--after', cursor] : [])];
    const oracle = run('oracle', args);
    const native = run('native', args);
    comparisons += 1;
    if (oracle.status !== native.status || !oracle.bytes.equals(native.bytes)) throw new Error(`Continuation parity failed at page ${page + 1}`);
    const parsed: { next_cursor?: string } = JSON.parse(oracle.bytes.toString().split('\0')[0]);
    cursor = parsed.next_cursor;
    if (!cursor) break;
  }
}

for (const intent of ['orient', 'handoff']) {
  for (const controls of [
    [], ['--limit', '1'], ['--limit', '50'],
    ['--token-budget', '256'], ['--token-budget', '1000'], ['--token-budget', '5000'],
    ['--section', 'blockers'], ['--section', 'activity', '--activity-limit', '2'],
  ]) {
    for (const encoding of [[], ['--json']]) {
      const args = ['context', '--for', intent, ...controls, ...encoding];
      const oracle = run('oracle', args);
      const native = run('native', args);
      if (oracle.status !== native.status || !oracle.bytes.equals(native.bytes)) {
        writeFileSync(join(root, 'oracle-output.private'), oracle.bytes);
        writeFileSync(join(root, 'native-output.private'), native.bytes);
        throw new Error(`Intent parity failed: ${args.join(' ')}`);
      }
      comparisons++;
    }
  }
}
console.log(JSON.stringify({ phase: 'context-parity', comparisons }));

/** Return the nearest-rank latency percentile. */
function percentile(values: number[], quantile: number): number {
  const sorted = [...values].sort((a, b) => a - b);
  return Math.round(sorted[Math.ceil(sorted.length * quantile) - 1] * 10) / 10;
}

const samples: { command: string; runtime: string; round: number; ms: number }[] = [];
const timings = [];
const unavailableTimings: { command: string; reason: string }[] = [];
const measurements = [
  ...[[], ['--depth', 'deep']].map(controls => {
    const args = ['context', ...controls, '--limit', '10'];
    return { args, label: args.join(' ') };
  }),
  { args: ['deps', [...roots][0], '--format', 'context', '--token-budget', '5000', '--json'], label: 'deps <relationship-root> --format context --token-budget 5000 --json' },
];
for (const { args, label } of measurements) {
  rmSync(join(tracker, 'runtime'), { recursive: true, force: true });
  const oracle = run('oracle', args);
  const native = run('native', args);
  const unavailable = benchmarkPreflight(oracle, native, label, args[0] === 'deps');
  if (unavailable) { unavailableTimings.push({ command: label, reason: unavailable }); continue; }
  for (let round = 0; round < sampleCount; round += 1) {
    const order: ('native' | 'oracle')[] = round % 2 === 0 ? ['native', 'oracle'] : ['oracle', 'native'];
    for (const runtime of order) {
      const result = run(runtime, args);
      benchmarkPreflight(oracle, result, label);
      samples.push({ command: label, runtime, round, ms: result.ms });
    }
    if ((round + 1) % 5 === 0) console.log(JSON.stringify({ phase: 'timing', command: label, rounds: round + 1 }));
  }
  for (const runtime of ['native', 'oracle']) {
    const values = samples.filter(row => row.command === label && row.runtime === runtime).map(row => row.ms);
    timings.push({ command: label, runtime, samples: values.length, p50_ms: percentile(values, 0.5), p95_ms: percentile(values, 0.95) });
  }
}
verifyInputs();
const receipt = {
  oracle: pin, oracle_driver_sha256: driverHash, clock, comparisons, context_comparisons: comparisons - packetComparisons, packet_comparisons: packetComparisons, packet_roots: roots.size,
  item_count: [...before.keys()].filter(key => key.endsWith('.toon')).length,
  authoritative_files: before.size, authoritative_unchanged: true,
  binary_sha256: binaryHash,
  timings, samples, unavailable_timings: unavailableTimings,
};
writeFileSync(output, `${JSON.stringify(receipt, null, 2)}\n`);
console.log(JSON.stringify({ comparisons, authoritative_unchanged: true, timings }));
