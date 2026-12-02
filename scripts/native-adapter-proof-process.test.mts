import assert from 'node:assert/strict';
import { EventEmitter, once } from 'node:events';
import { existsSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, type Socket } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { PassThrough } from 'node:stream';
import { test } from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';
import { collectProof, signalProof, spawnProof } from './native-adapter-proof-process.mts';

const proofSignals = {
  SIGINT: true, SIGTERM: true, SIGKILL: true,
} satisfies Record<Parameters<typeof signalProof>[1], true>;

/** Reassign the simulated OS identity independently of exit, disconnect and pipe closure. */
function recordingChild() {
  let owner = 'proof';
  const attempts: string[] = [];
  const child = Object.assign(new EventEmitter(), {
    connected: true, exitCode: null as number | null, signalCode: null as NodeJS.Signals | null,
    stdout: new PassThrough(), stderr: new PassThrough(),
    kill(signal: NodeJS.Signals = 'SIGTERM') {
      attempts.push(`${owner}:child:${signal}`);
      child.emit('attempt');
      return true;
    },
    send(message: unknown): boolean {
      attempts.push(`${owner}:group:${String(message)}`);
      child.emit('attempt');
      return true;
    },
  });
  // An implementation that looks up this number could address the replacement.
  Object.defineProperty(child, 'pid', { get() { throw new Error('looked up a reusable numeric PID'); } });
  return { child, attempts, replace() { owner = 'replacement'; } };
}

test('proof interrupts and cleanup skip both ordinary and signalled leader exits', () => {
  for (const signal of Object.keys(proofSignals) as (keyof typeof proofSignals)[]) {
    for (const exit of ['code', 'signal'] as const) {
      const { child, attempts, replace } = recordingChild();
      signalProof(child, signal);
      replace();
      if (exit === 'code') child.exitCode = 0;
      else child.signalCode = signal;
      signalProof(child, signal);
      signalProof(child, 'SIGKILL');
      assert.deepEqual(attempts, [`proof:${process.platform === 'win32' ? 'child' : 'group'}:${signal}`]);
    }
  }
});

test('a disconnected supervisor cannot receive an interrupt before exit is observed', { skip: process.platform === 'win32' }, () => {
  const { child, attempts, replace } = recordingChild();
  replace();
  child.connected = false;
  signalProof(child, 'SIGINT');
  signalProof(child, 'SIGKILL');
  assert.deepEqual(attempts, []);
});

test('PID reuse during delivery cannot retarget an in-flight channel write', { skip: process.platform === 'win32' }, () => {
  const { child, attempts, replace } = recordingChild();
  let writes = 0;
  Object.defineProperty(child, 'connected', { get() { replace(); return true; } });
  // The old pipe just closed. No process with the replacement PID inherits its endpoint.
  child.send = () => { writes++; return false; };
  signalProof(child, 'SIGINT');
  assert.equal(writes, 1);
  assert.deepEqual(attempts, []);
});

test('timeout escalates only while the original proof is live', async () => {
  for (const exitsAfterTerm of [false, true]) {
    const { child, attempts, replace } = recordingChild();
    const terminated = once(child, 'attempt');
    const result = collectProof(child, 1, 15);
    await terminated;
    const target = process.platform === 'win32' ? 'child' : 'group';
    const graceful = 'SIGTERM';
    assert.deepEqual(attempts, [`proof:${target}:${graceful}`]);
    if (exitsAfterTerm) { replace(); child.signalCode = 'SIGTERM'; }
    await delay(25);
    child.emit('close', null);
    assert.equal((await result).error?.message, 'bounded compilation/test timeout');
    assert.deepEqual(attempts, exitsAfterTerm ? [`proof:${target}:${graceful}`]
      : [`proof:${target}:${graceful}`, `proof:${target}:SIGKILL`]);
  }
});

test('buffered diagnostics and close never signal a replacement', async () => {
  for (const exited of [false, true]) {
    const { child, attempts, replace } = recordingChild();
    const result = collectProof(child);
    if (exited) { replace(); child.exitCode = 1; }
    child.stderr.write('x'.repeat(2_097_153));
    child.exitCode = 1;
    replace();
    child.emit('close', 1);
    const outcome = await result;
    assert.equal(outcome.stderr, '');
    assert.equal(outcome.error?.message, 'diagnostic byte ceiling');
    assert.deepEqual(attempts, exited ? [] : [`proof:${process.platform === 'win32' ? 'child' : 'group'}:SIGKILL`]);
  }
});

test('proof output keeps a completed failure distinct from an unlaunchable command', async () => {
  const options = { cwd: process.cwd(), env: process.env };
  const failed = await collectProof(spawnProof(process.execPath, ['-e',
    "process.stdout.write('proof output'); process.stderr.write('diagnostic'); process.exitCode = 101;"], options));
  assert.deepEqual(failed, { status: 101, stdout: 'proof output', stderr: 'diagnostic', error: undefined });
  const missing = await collectProof(spawnProof(join(options.cwd, 'missing-proof-executable'), [], options));
  assert.ok(missing.error);
  assert.match(missing.error.message, /ENOENT|not found/i);
  assert.equal(missing.stdout, '');
});

test('a signalled command cannot report success even when the runtime ignores its signal', { skip: process.platform === 'win32' }, async () => {
  for (const signal of ['PIPE', 'TERM']) {
    const result = await collectProof(spawnProof('/bin/sh', ['-c', `kill -${signal} $$`],
      { cwd: process.cwd(), env: {} }));
    assert.equal(result.error, undefined);
    assert.notEqual(result.status, 0, signal);
  }
});

for (const scenario of [
  'supervisor stalled at deadline', 'caller stalled at deadline',
  'supervisor stalled during explicit cleanup', 'supervisor stalled with a broken notice pipe',
  'supervisor stalled during explicit cleanup with a broken notice pipe',
] as const) {
  test(`hard stop cleans the proof tree with the ${scenario}`, { skip: process.platform === 'win32', timeout: 15000 }, async () => {
    const stalledCaller = scenario.startsWith('caller');
    const explicit = scenario.includes('explicit cleanup');
    const brokenNotice = scenario.endsWith('notice pipe');
    const root = mkdtempSync(join(tmpdir(), 'proof-stall-'));
    const server = createServer();
    const socketPath = join(root, 'witness');
    let witnessSocket: Socket | undefined;
    try {
      server.listen(socketPath);
      await once(server, 'listening');
      const connected = new Promise<Socket>(resolve => server.once('connection', resolve));
      const witness = `const socket = require('node:net').connect(${JSON.stringify(socketPath)});
        process.on('SIGTERM', () => {});
        socket.on('data', () => process.exit(0));
        setTimeout(() => socket.end('expired'), 8000);`;
      const program = `require('node:child_process').spawn(process.execPath, ['-e', ${JSON.stringify(witness)}], {stdio:'ignore'});
        ${stalledCaller ? "process.on('SIGTERM', () => {});" : ''}
        const check = setInterval(() => {
          if (require('node:fs').existsSync('finish')) {
            clearInterval(check);
            setTimeout(() => { require('node:fs').writeFileSync('exited', ''); process.exit(0); }, 120);
          }
        }, 10);`;
      const child = spawnProof(process.execPath, ['-e', program], { cwd: root, env: {} });
      try {
        const stdio: readonly (NodeJS.ReadableStream | NodeJS.WritableStream | null | undefined)[] = child.stdio;
        const notices = stdio[5];
        const guardReady = brokenNotice && notices ? once(notices, 'data') : undefined;
        witnessSocket = await Promise.race([connected, once(child, 'close').then(() => {
          throw new Error('proof exited before its descendant connected');
        })]);
        let observed = '';
        witnessSocket.setEncoding('utf8').on('data', (chunk: string) => { observed += chunk; });
        const closed = once(witnessSocket, 'close');
        if (!stalledCaller) assert.ok(child.kill('SIGSTOP'));
        if (brokenNotice) {
          assert.ok(notices && 'destroy' in notices && typeof notices.destroy === 'function');
          assert.equal(String((await guardReady)?.[0]), 'ready\n');
          notices.destroy();
        }
        const result = collectProof(child, explicit && !brokenNotice ? 5000 : 25, stalledCaller ? 1000 : 50);
        if (explicit) signalProof(child, 'SIGKILL');
        if (explicit && brokenNotice) {
          // Observe the explicit SIGKILL after the deadline, with no notice channel.
          Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 300);
        }
        if (stalledCaller) {
          writeFileSync(join(root, 'finish'), '');
          Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 1350);
          assert.ok(existsSync(join(root, 'exited')), 'the command must exit during the caller stall');
        }
        const outcome = await Promise.race([
          Promise.all([result, closed]).then(([finished]) => finished),
          delay(1700).then(() => undefined),
        ]);
        assert.ok(outcome, 'proof and descendant did not both terminate without resuming the stalled process');
        assert.equal(outcome.error?.message, explicit ? undefined : 'bounded compilation/test timeout');
        assert.equal(child.signalCode, 'SIGKILL');
        assert.equal(observed, '');
      } finally {
        witnessSocket?.end('stop');
        if (child.exitCode === null && child.signalCode === null) {
          if (!stalledCaller) child.kill('SIGCONT');
          signalProof(child, 'SIGKILL');
          if (child.connected) child.disconnect();
        }
      }
    } finally { server.close(); rmSync(root, { recursive: true, force: true }); }
  });
}

test('accepted completion keeps the grace SIGKILL after the supervisor exits', {
  skip: process.platform === 'win32', timeout: 20000,
}, async () => {
  const root = mkdtempSync(join(tmpdir(), 'proof-grace-exit-'));
  const server = createServer();
  const socketPath = join(root, 'witness');
  let witnessSocket: Socket | undefined;
  let child: ReturnType<typeof spawnProof> | undefined;
  try {
    server.listen(socketPath);
    await once(server, 'listening');
    const connected = new Promise<Socket>(resolve => server.once('connection', resolve));
    const witness = `const socket = require('node:net').connect(${JSON.stringify(socketPath)});
      process.on('SIGTERM', () => socket.write('term'));
      socket.on('data', () => process.exit(0));
      setTimeout(() => socket.end('expired'), 8000);`;
    // Exit only when released, after the caller can stop the supervisor between
    // completion acceptance and the supervisor's own exit.
    const program = `require('node:child_process').spawn(process.execPath, ['-e', ${JSON.stringify(witness)}], {stdio:'ignore'});
      const check = setInterval(() => {
        if (require('node:fs').existsSync('release')) { clearInterval(check); process.exit(0); }
      }, 10);`;
    child = spawnProof(process.execPath, ['-e', program], { cwd: root, env: {} });
    const stdio: readonly (NodeJS.ReadableStream | NodeJS.WritableStream | null | undefined)[] = child.stdio;
    const commands = stdio[4];
    const notices = stdio[5];
    if (!commands || !('write' in commands) || !notices || !('resume' in notices)) {
      throw new Error('proof control pipes missing');
    }
    const ready = once(notices, 'data');
    notices.resume();
    witnessSocket = await Promise.race([connected, delay(4000).then(() => {
      throw new Error('proof exited before its descendant connected');
    })]);
    assert.equal(String((await ready)[0]), 'ready\n');
    notices.on('data', () => {});
    const stopped = once(child, 'message').then(() => {
      assert.equal(child?.kill('SIGSTOP'), true, 'supervisor must still be alive when completion is accepted');
    });
    commands.write(JSON.stringify({ timeoutMs: 600, graceMs: 1800 }) + '\n');
    writeFileSync(join(root, 'release'), '');
    await stopped;
    let observed = '';
    witnessSocket.setEncoding('utf8').on('data', (chunk: string) => { observed += chunk; });
    const descendantClosed = once(witnessSocket, 'close');
    const termed = await Promise.race([
      (async () => { while (!observed.includes('term')) await delay(20); return true; })(),
      delay(2500).then(() => false),
    ]);
    assert.equal(termed, true, 'deadline must SIGTERM the descendant while the supervisor is stopped');
    assert.equal(child.exitCode, null);
    assert.equal(child.signalCode, null);
    assert.equal(child.kill('SIGCONT'), true);
    const supervisorExit = await Promise.race([
      once(child, 'exit').then(([code, signal]) => ({ code, signal })),
      delay(1000).then(() => undefined),
    ]);
    assert.deepEqual(supervisorExit, { code: 0, signal: null },
      'the supervisor must exit during grace after completion was accepted');
    await delay(400);
    assert.equal(witnessSocket.destroyed, false, 'SIGKILL must wait out the grace period after the supervisor exits');
    assert.equal(observed, 'term');
    const died = await Promise.race([descendantClosed.then(() => true), delay(2200).then(() => false)]);
    assert.equal(died, true, 'the grace SIGKILL must still reap a TERM-resistant descendant');
    assert.equal(observed, 'term');
  } finally {
    witnessSocket?.end('stop');
    if (child && child.exitCode === null && child.signalCode === null) {
      child.kill('SIGCONT');
      signalProof(child, 'SIGKILL');
      if (child.connected) child.disconnect();
    }
    server.close();
    rmSync(root, { recursive: true, force: true });
  }
});

for (const pipes of ['inherited', 'closed'] as const) {
  test(`timeout reaches a live descendant with ${pipes} diagnostic pipes`, { skip: process.platform === 'win32', timeout: 15000 }, async () => {
    const root = mkdtempSync(join(tmpdir(), 'proof-descendant-'));
    const server = createServer();
    const socketPath = join(root, 'witness');
    try {
      server.listen(socketPath);
      await once(server, 'listening');
      const connected = new Promise<Socket>(resolve => server.once('connection', resolve));
      // This independent connection closes when the descendant dies, even if the supervisor died earlier.
      const witness = `const socket = require('node:net').connect(${JSON.stringify(socketPath)});
        process.on('SIGTERM', () => socket.write('term'));
        setTimeout(() => socket.end('expired'), 7000);`;
      // With inherited pipes the command exits before the timeout. With closed pipes it exits on TERM.
      const descendant = pipes === 'inherited' ? `process.stdin.resume().once('end', () => { ${witness} });` : witness;
      const stdio = pipes === 'inherited' ? ['pipe', 'inherit', 'inherit'] : 'ignore';
      const program = `require('node:child_process').spawn(process.execPath, ['-e', ${JSON.stringify(descendant)}],
        {stdio:${JSON.stringify(stdio)}}); ${pipes === 'inherited' ? 'process.exit(0);' : ''}`;
      const child = spawnProof(process.execPath, ['-e', program], { cwd: root, env: {} });
      try {
        const socket = await Promise.race([connected, once(child, 'close').then(() => {
          throw new Error('proof exited before its descendant connected');
        })]);
        let observed = '';
        socket.setEncoding('utf8').on('data', (chunk: string) => { observed += chunk; });
        const closed = once(socket, 'close');
        const result = collectProof(child, 25, 250);
        await closed;
        assert.equal(observed, 'term');
        assert.equal((await result).error?.message, 'bounded compilation/test timeout');
        assert.equal(child.signalCode, 'SIGKILL');
      } finally {
        // Disconnect also releases the tree when the group-signal behavior itself is under test.
        if (child.connected) child.disconnect();
      }
    } finally { server.close(); rmSync(root, { recursive: true, force: true }); }
  });
}
