import assert from 'node:assert/strict';
import childProcess, { spawn, type ChildProcess } from 'node:child_process';
import { once } from 'node:events';
import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
import { join } from 'node:path';
import { test } from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';
import { bindProcessSignal, processStartTime, runContextProof } from './context-proof-process.mts';
import { collectProof, spawnProof } from './native-adapter-proof-process.mts';

const options = { cwd: process.cwd(), env: { ...process.env, PM_TELEMETRY_DISABLED: '1', PM_SENTRY_DISABLED: '1' } };

test('PID identity is captured at spawn and rechecked for each escalation', { timeout: 30_000 }, async () => {
  const child = spawn(process.execPath, ['-e', 'setTimeout(() => {}, 30_000)']);
  const closed = once(child, 'close');
  try {
    assert.ok(child.pid);
    const stamp = processStartTime(child.pid);
    assert.ok(stamp, 'the runner must expose the actual child creation/start time');
    const signals: string[] = [];
    const target = { pid: child.pid, exitCode: null, signalCode: null, kill: (signal?: string | number) => {
      signals.push(String(signal));
      return true;
    } };
    let replaced = false;
    let reads = 0;
    const stop = bindProcessSignal(target, pid => {
      assert.equal(pid, child.pid);
      reads++;
      return replaced ? `${stamp}-replacement` : processStartTime(pid);
    });
    assert.equal(reads, 1, 'capture must happen before returning the registered signal handle');
    assert.equal(stop.startedAt, stamp);
    stop.signal('SIGTERM');
    replaced = true;
    stop.signal('SIGKILL');
    assert.equal(reads, 3);
    assert.deepEqual(signals, ['SIGTERM'], 'a recycled PID receives no escalation');
    let hasStamp = false;
    const unavailableAtSpawn = bindProcessSignal(target, () => hasStamp ? stamp : undefined);
    hasStamp = true;
    unavailableAtSpawn.signal('SIGKILL');
    assert.deepEqual(signals, ['SIGTERM'], 'cannot adopt an identity after spawn');
  } finally {
    child.kill('SIGKILL'); // Only the live test fixture, never the substituted identity.
    await closed;
  }
});

test('context proof drains without a process-list command or readable procfs', {
  skip: process.platform === 'win32', timeout: 15_000,
}, async ({ mock }) => {
  /** Leave real process transport intact while denying generation probes in this test process. */
  const denyProcessTable = <T extends (...args: never[]) => unknown>(original: T): T => new Proxy(original, {
    apply(target, receiver, args) {
      if (typeof args[0] === 'string' && /(?:^|\/)ps$|^\/proc\//.test(args[0])) {
        throw Object.assign(new Error('process table unavailable'), { code: 'ENOENT' });
      }
      return Reflect.apply(target, receiver, args);
    },
  });
  const probes = [mock.method(childProcess, 'spawnSync', denyProcessTable(childProcess.spawnSync)),
    mock.method(childProcess, 'execFileSync', denyProcessTable(childProcess.execFileSync)),
    mock.method(fs, 'readFileSync', denyProcessTable(fs.readFileSync))];
  syncBuiltinESMExports();
  try {
    assert.equal(processStartTime(process.pid), undefined);
    const outcome = await runContextProof(process.execPath, ['-e', "console.log('proof complete')"],
      { ...options, env: { ...options.env, PATH: '' } });
    assert.ifError(outcome.error);
    assert.equal(outcome.status, 0);
    assert.equal(outcome.stdout.trim(), 'proof complete');
    assert.equal(outcome.drained, true);
  } finally {
    for (const probe of probes) probe.mock.restore();
    syncBuiltinESMExports();
  }
});

test('a rejected stop cannot make collection wait for close forever', { timeout: 3000 }, async () => {
  // Substitute a real child with unresponsive watchdog pipes and reject its
  // direct stop. The test owns and reaps this exact child separately.
  const stuck = spawn(process.execPath, ['-e', 'setTimeout(() => {}, 30_000)'], {
    stdio: ['ignore', 'pipe', 'pipe', 'ipc', 'pipe', 'pipe'],
  });
  const exited = once(stuck, 'exit');
  const stops: string[] = [];
  const proof = spawnProof(process.execPath, [], { ...options, bindIdentity: (child: ChildProcess) => {
    assert.equal(child, stuck);
    return { signal(request) { stops.push(request); throw new Error('test termination failure'); } };
  } }, () => stuck);
  try {
    const outcome = await Promise.race([collectProof(proof, 10, 10, { drainMs: 30 }), delay(1000, undefined, { ref: false })]);
    assert.ok(outcome, 'failed termination must settle before the test watchdog');
    assert.equal(outcome.status, null);
    assert.match(outcome.error?.message ?? '', /timeout/);
    assert.ok(stops.includes('SIGKILL'));
    assert.equal(stuck.connected, false);
    const pipes = Array.from(stuck.stdio);
    assert.equal(pipes[4]?.destroyed, true);
    assert.equal(pipes[5]?.destroyed, true);
  } finally {
    if (stuck.connected) stuck.disconnect();
    for (const pipe of stuck.stdio) pipe?.destroy();
    stuck.kill('SIGKILL');
    await exited;
  }
});

test('context proof retains its timeout diagnostic after draining', { timeout: 40_000 }, async () => {
  const timedOut = await runContextProof(process.execPath, ['-e', 'setTimeout(() => {}, 30_000)'], options,
    { timeoutMs: 100, graceMs: 50, drainMs: 300 });
  assert.match(timedOut.error?.message ?? '', /bounded compilation\/test timeout/);
});

test('context proof retains its output ceiling and stderr after draining', { timeout: 40_000 }, async () => {
  const flooded = await runContextProof(process.execPath, ['-e',
    "process.stderr.write('retained diagnostic\\n'); setTimeout(() => process.stdout.write('x'.repeat(3_000_000)), 100);"], options, { drainMs: 1000 });
  assert.match(flooded.error?.message ?? '', /diagnostic byte ceiling/);
  assert.match(flooded.stderr, /retained diagnostic/);
});

test('Windows wrapper launch failure keeps its command diagnostic', {
  skip: process.platform !== 'win32', timeout: 30_000,
}, async () => {
  const outcome = await runContextProof(join(options.cwd, 'missing-context-proof.exe'), [], options);
  assert.notEqual(outcome.status, 0);
  assert.equal(outcome.drained, true, outcome.stderr);
  assert.match(outcome.stderr, /\bRun\b.*(?:exception|error)|(?:exception|error).*\bRun\b/i);
});
