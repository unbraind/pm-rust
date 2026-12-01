import assert from 'node:assert/strict';
import { EventEmitter, once } from 'node:events';
import { mkdtempSync, rmSync } from 'node:fs';
import { createServer, type Socket } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { PassThrough } from 'node:stream';
import { test } from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';
import { collectProof, signalProof, spawnProof } from './native-adapter-proof-process.mts';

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
  for (const signal of ['SIGINT', 'SIGTERM'] as const) {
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
    const graceful = process.platform === 'win32' ? 'SIGTERM' : 'timeout';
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
