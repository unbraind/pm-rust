import assert from 'node:assert/strict';
import { ChildProcess, execFile, spawn } from 'node:child_process';
import { EventEmitter, once } from 'node:events';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, type Socket } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { PassThrough } from 'node:stream';
import { test } from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { promisify } from 'node:util';
import { Worker } from 'node:worker_threads';
import { collectProof, monitorProofWatchdog, signalProof, spawnProof, watchProof } from './native-adapter-proof-process.mts';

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

test('the registered watchdog pipe receives live requests and skips reused leader identities', {
  skip: process.platform === 'win32',
}, async () => {
  const child = spawnProof(process.execPath, ['-e', 'setTimeout(() => {}, 8000)'], { cwd: process.cwd(), env: {} });
  const closed = once(child, 'close');
  const commands = child.stdio[4];
  assert.ok(commands && 'write' in commands);
  const write = commands.write;
  const live = { exitCode: child.exitCode, signalCode: child.signalCode };
  try {
    for (const exit of ['code', 'signal'] as const) {
      let owner = 'proof';
      const attempts: string[] = [];
      commands.write = (line: unknown) => {
        attempts.push(`${owner}:${String(line).trimEnd()}`);
        return true;
      };
      signalProof(child, 'SIGINT');
      owner = 'replacement';
      Object.assign(child, exit === 'code' ? { exitCode: 0 } : { signalCode: 'SIGTERM' });
      signalProof(child, 'SIGTERM');
      signalProof(child, 'SIGKILL');
      assert.deepEqual(attempts, ['proof:"SIGINT"']);
      Object.assign(child, live);
    }
  } finally {
    Object.assign(child, live);
    commands.write = write;
    signalProof(child, 'SIGKILL');
    await closed;
  }
});

test('timeout escalates only while the original proof is live', async ({ mock }) => {
  mock.timers.enable({ apis: ['setTimeout'] });
  for (const exitsAfterTerm of [false, true]) {
    const { child, attempts, replace } = recordingChild();
    const result = collectProof(child, 1, 15);
    mock.timers.tick(1);
    const target = process.platform === 'win32' ? 'child' : 'group';
    const graceful = 'SIGTERM';
    assert.deepEqual(attempts, [`proof:${target}:${graceful}`]);
    if (exitsAfterTerm) { replace(); child.signalCode = 'SIGTERM'; }
    mock.timers.tick(15);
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

test('a supervisor launch failure without stdio is collected after close', async () => {
  for (const code of ['EMFILE', 'ENFILE']) {
    const failure = Object.assign(new Error(`spawn ${code}`), { code });
    const child = new ChildProcess();
    Object.defineProperties(child, {
      stdio: { value: undefined }, stdout: { value: null }, stderr: { value: null },
    });
    let closed = false;
    const launched = spawnProof(process.execPath, [], { cwd: process.cwd(), env: {} }, () => {
      process.nextTick(() => {
        child.emit('error', failure);
        queueMicrotask(() => {
          closed = true;
          child.emit('close', -1);
        });
      });
      return child;
    });
    assert.equal(launched, child);
    const result = await collectProof(launched);
    assert.equal(closed, true);
    assert.deepEqual(result, { status: -1, stdout: '', stderr: '', error: failure });
  }
});

test('a signalled command cannot report success even when the runtime ignores its signal', { skip: process.platform === 'win32' }, async () => {
  for (const signal of ['PIPE', 'TERM']) {
    const result = await collectProof(spawnProof('/bin/sh', ['-c', `kill -${signal} $$`],
      { cwd: process.cwd(), env: {} }));
    assert.equal(result.error, undefined);
    assert.notEqual(result.status, 0, signal);
  }
});

type WatchdogStep = {
  at: number;
  event?: 'disconnect' | 'disconnect before guard IPC' | 'caller-disconnected' | 'break notice' | 'EOF' | 'release';
  expected: string[] | { exit: number };
};

/** Drive the real watchdog with delayed timers and record its group signal attempts. */
async function checkWatchdog(steps: WatchdogStep[], mode: 'watchdog' | 'supervise' = 'watchdog'): Promise<void> {
  const root = mkdtempSync(join(tmpdir(), 'proof-watchdog-clock-'));
  const clock = join(root, 'clock.mjs');
  writeFileSync(clock, `import childProcess from 'node:child_process';
import { syncBuiltinESMExports } from 'node:module';

if (process.argv[2] === 'supervise') {
  // Forward test clock ticks on the same IPC channel as disconnect requests.
  // Simulate the caller's disconnect event while leaving test reporting attached.
  const signals = [];
  process.kill = (pid, signal) => {
    if (pid !== 0) throw new Error('expected a group signal');
    signals.push(signal);
    return true;
  };
  const spawn = childProcess.spawn;
  childProcess.spawn = (...args) => {
    const child = spawn(...args);
    if (args[1]?.[1] === 'watchdog') {
      const emit = child.emit;
      if (process.env.PROOF_HOLD_GUARD_READY) {
        child.emit = (event, ...values) =>
          (event === 'message' && values[0] === 'ready') || emit.call(child, event, ...values);
      }
      child.on('message', message => {
        if (message === 'armed') process.send(message);
        if (Array.isArray(message)) process.send([...signals.splice(0), ...message]);
      });
      process.on('message', ({ at, event }) => {
        if (event === 'disconnect') process.emit('disconnect');
        if (event === 'disconnect before guard IPC') {
          const connected = child.connected;
          child.connected = false;
          process.emit('disconnect');
          child.connected = connected;
          emit.call(child, 'message', 'ready');
        }
        child.send({ at });
      });
    } else if (process.env.PROOF_HOLD_GUARD_READY) {
      signals.push('work launched');
    }
    return child;
  };
  syncBuiltinESMExports();
} else if (process.argv[2] === 'watchdog') {
  let now = 0;
  const timers = [];
  const signals = [];
  Object.defineProperty(performance, 'now', { value: () => now });
  globalThis.setTimeout = (run, after) => {
    timers.push({ at: now + after, run });
    timers.sort((a, b) => a.at - b.at);
    if (process.env.PROOF_SUPERVISOR_CLOCK && now === 0) process.send('armed');
  };
  process.kill = (pid, signal) => {
    if (pid !== 0) throw new Error('expected a group signal');
    signals.push(signal);
    return true;
  };
  process.on('message', message => {
    if (typeof message !== 'object') return;
    const { at, event } = message;
    now = at;
    if (event === 'disconnect') process.emit('disconnect');
    if (event === 'EOF') process.stdin.emit('end');
    while (timers.length && timers[0].at <= now) timers.shift().run();
    process.send(signals.splice(0));
  });
}
`);
  const entry = fileURLToPath(new URL('./native-adapter-proof-process.mts', import.meta.url));
  const supervised = mode === 'supervise';
  const args = supervised ? [entry, mode, process.execPath, '-e', '']
    : ['--import', pathToFileURL(clock).href, entry, mode];
  const child = spawn(process.execPath, args, {
    detached: true,
    env: supervised ? {
      NODE_OPTIONS: `--import=${pathToFileURL(clock).href}`,
      PROOF_SUPERVISOR_CLOCK: '1',
      ...(steps.some(({ event }) => event === 'disconnect before guard IPC') ? { PROOF_HOLD_GUARD_READY: '1' } : {}),
    } : {},
    stdio: supervised ? ['ignore', 'ignore', 'inherit', 'ipc', 'pipe', 'pipe'] : ['pipe', 'pipe', 'inherit', 'ipc'],
  });
  const closed = new Promise<{ exit: number | null }>(resolve => child.once('close', exit => resolve({ exit })));
  const messages = new EventEmitter();
  child.on('message', message => {
    if (Array.isArray(message) || message === 'ready' || message === 'finish' || message === 'armed') {
      messages.emit('reply', message);
    }
  });
  /** Exit is itself an observation when completion precedes the deadline. */
  const next = () => Promise.race([closed, once(messages, 'reply', { signal: AbortSignal.timeout(6000) })
    .then(([message]) => message)]);
  const stdio: readonly (NodeJS.ReadableStream | NodeJS.WritableStream | null | undefined)[] = child.stdio;
  const commands = supervised ? stdio[4] : child.stdin;
  const notices = supervised ? stdio[5] : child.stdout;
  try {
    assert.ok(commands && 'write' in commands && notices && 'read' in notices && 'destroy' in notices);
    assert.equal(typeof notices.destroy, 'function');
    if (supervised) {
      notices.resume();
      const armed = next();
      commands.write('{"timeoutMs":10,"graceMs":20}\n');
      assert.equal(await armed, 'armed');
    } else {
      assert.equal(await next(), 'ready');
      notices.resume();
      const finished = next();
      commands.write('{"timeoutMs":10,"graceMs":20}\n"finish"\n');
      assert.equal(await finished, 'finish');
    }
    for (const { at, event, expected } of steps) {
      if (event === 'break notice') {
        const closedNotice = once(notices, 'close');
        notices.destroy();
        await closedNotice;
      }
      const observed = next();
      if (event === 'release') {
        commands.write('"release"\n');
      } else {
        if (event === 'caller-disconnected') child.send(event);
        child.send({ at, event });
      }
      assert.deepEqual(await observed, expected);
    }
  } finally {
    if (commands && 'end' in commands) commands.end();
    if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL');
    await closed;
    rmSync(root, { recursive: true, force: true });
  }
}

test('an overdue completion disconnect starts watchdog grace before the timer callback', {
  skip: process.platform === 'win32',
}, async () => {
  await checkWatchdog([
    { at: 11, event: 'disconnect', expected: ['SIGTERM'] },
    { at: 30, expected: [] },
    { at: 31, expected: ['SIGKILL'] },
  ]);
});

test('a delayed watchdog timer gives the group the full TERM-to-KILL grace', {
  skip: process.platform === 'win32',
}, async () => {
  await checkWatchdog([
    { at: 50, expected: ['SIGTERM'] },
    { at: 69, expected: [] },
    { at: 70, expected: ['SIGKILL'] },
  ]);
});

test('caller IPC disconnect keeps watchdog grace after TERM', { skip: process.platform === 'win32' }, async () => {
  await checkWatchdog([
    { at: 10, expected: ['SIGTERM'] },
    { at: 11, event: 'disconnect', expected: [] },
    { at: 29, expected: [] },
    { at: 30, expected: ['SIGKILL'] },
  ], 'supervise');
});

test('caller IPC disconnect before watchdog expiry kills immediately', { skip: process.platform === 'win32' }, async () => {
  await checkWatchdog([{ at: 9, event: 'disconnect', expected: ['SIGKILL'] }], 'supervise');
});

test('caller disconnect before guard IPC readiness is forwarded without starting work', {
  skip: process.platform === 'win32',
}, async () => {
  await checkWatchdog([{ at: 9, event: 'disconnect before guard IPC', expected: ['SIGKILL'] }], 'supervise');
});

test('caller IPC loss before expiry kills even after accepted completion', {
  skip: process.platform === 'win32',
}, async () => {
  await checkWatchdog([
    { at: 9, expected: [] },
    { at: 9, event: 'caller-disconnected', expected: ['SIGKILL'] },
  ]);
});

test('release after accepted completion exits quietly before the watchdog deadline', {
  skip: process.platform === 'win32',
}, async () => {
  await checkWatchdog([{ at: 9, event: 'release', expected: { exit: 0 } }]);
});

test('accepted completion still kills on command EOF before the forwarded caller disconnect', {
  skip: process.platform === 'win32',
}, async () => {
  await checkWatchdog([
    { at: 9, event: 'EOF', expected: ['SIGKILL'] },
    { at: 9, event: 'caller-disconnected', expected: [] },
  ]);
});

function arrivalOrders<T>(events: readonly T[]): T[][] {
  if (events.length === 0) return [[]];
  return events.flatMap((first, index) =>
    arrivalOrders(events.filter((_, position) => position !== index)).map(rest => [first, ...rest]));
}

test('watchdog cleanup and release hold across every shutdown event order', ({ mock }) => {
  mock.timers.enable({ apis: ['setTimeout'] });
  const lossEvents = ['EOF', 'IPC disconnect', 'guard exit', 'deadline'] as const;
  for (const events of [...arrivalOrders(lossEvents), ...arrivalOrders([...lossEvents, 'release'] as const)]) {
    const trace = events.join(' → ');
    let now = 0;
    let guardAlive = true;
    let commandOpen = true;
    let released = false;
    let descendantAlive = true;
    let completions = 0;
    const signals: string[] = [];
    const signalGroup = (signal: string) => {
      signals.push(`${signal} at ${now}`);
      if (signal === 'SIGKILL') descendantAlive = false;
    };
    const guard = new ChildProcess();
    const commands = new PassThrough();
    const messages: unknown[] = [];
    guard.on('message', message => messages.push(message));
    monitorProofWatchdog(guard, () => { completions++; }, () => signalGroup('SIGKILL'));
    const disconnect = watchProof(commands, {
      now: () => now,
      schedule: (callback, ms) => setTimeout(() => { if (guardAlive) callback(); }, ms),
      signalGroup,
      notify: () => true,
      send: message => { guard.emit('message', message); },
      release: () => { released = true; },
    });
    commands.write('{"timeoutMs":10,"graceMs":20}\n"finish"\n');
    assert.deepEqual(messages, ['ready', 'finish'], trace);
    // The test drives readable EOF and guard exit independently of IPC delivery.
    for (const event of events) {
      switch (event) {
        case 'EOF':
          commandOpen = false;
          if (guardAlive) commands.emit('end');
          break;
        case 'IPC disconnect':
          if (guardAlive) disconnect();
          break;
        case 'guard exit':
          guardAlive = false;
          // A group SIGKILL also killed the supervisor, so it cannot observe close.
          if (descendantAlive) guard.emit('close', released ? 0 : 1, null);
          break;
        case 'release':
          if (guardAlive && commandOpen) commands.write('"release"\n');
          break;
        case 'deadline':
          now = 10;
          mock.timers.tick(10);
          break;
      }
    }
    const normal = events[0] === 'release';
    const timedOut = events[0] === 'deadline';
    now = 29;
    mock.timers.tick(19);
    if (timedOut) assert.equal(descendantAlive, true, trace);
    now = 30;
    mock.timers.tick(1);
    assert.deepEqual(signals, normal ? [] : timedOut ? ['SIGTERM at 10', 'SIGKILL at 30'] : ['SIGKILL at 0'], trace);
    assert.equal(descendantAlive, normal, trace);
    assert.equal(completions, Number(normal), trace);
    commands.destroy();
  }
});

test('a failed watchdog timeout notice triggers immediate KILL without TERM', {
  skip: process.platform === 'win32',
}, async () => {
  await checkWatchdog([{ at: 10, event: 'break notice', expected: ['SIGKILL'] }, { at: 30, expected: [] }]);
});

test('proof timeout documentation covers the normal grace and failed notice write', () => {
  const docs = readFileSync(new URL('../docs/native-changes-validation.md', import.meta.url), 'utf8').replace(/\s+/g, ' ');
  assert.match(docs, /On a normal timeout it sends `SIGTERM`.*?waits five seconds from that signal before sending `SIGKILL`/);
  assert.match(docs, /A failed timeout notice write triggers immediate `SIGKILL` before any `SIGTERM`/);
});

for (const scenario of [
  'supervisor stalled at deadline',
  'supervisor stalled during explicit cleanup', 'supervisor stalled with a broken notice pipe',
  'supervisor stalled during explicit cleanup with a broken notice pipe',
] as const) {
  test(`hard stop cleans the proof tree with the ${scenario}`, { skip: process.platform === 'win32', timeout: 15000 }, async () => {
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
      const program = `require('node:child_process').spawn(process.execPath, ['-e', ${JSON.stringify(witness)}], {stdio:'ignore'});`;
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
        assert.ok(child.kill('SIGSTOP'));
        if (brokenNotice) {
          assert.ok(notices && 'destroy' in notices && typeof notices.destroy === 'function');
          assert.equal(String((await guardReady)?.[0]), 'ready\n');
          notices.destroy();
        }
        const result = collectProof(child, explicit && !brokenNotice ? 5000 : 25, 50);
        if (explicit) signalProof(child, 'SIGKILL');
        if (explicit && brokenNotice) {
          // Observe the explicit SIGKILL after the deadline, with no notice channel.
          Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 300);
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
          child.kill('SIGCONT');
          signalProof(child, 'SIGKILL');
          if (child.connected) child.disconnect();
        }
      }
    } finally { server.close(); rmSync(root, { recursive: true, force: true }); }
  });
}

function recordedBeforeResume(wait: ReturnType<typeof Atomics.wait>, marker: number): boolean {
  return wait !== 'timed-out' && marker === 1;
}

test('a late close record cannot turn a timed-out wait into an ordered close', () => {
  for (const wait of ['ok', 'not-equal', 'timed-out'] as const) {
    assert.equal(recordedBeforeResume(wait, 0), false);
    assert.equal(recordedBeforeResume(wait, 1), wait !== 'timed-out', wait);
    assert.equal(recordedBeforeResume(wait, 2), false);
  }
});

test('hard stop cleans the proof tree with the caller stalled at deadline', {
  skip: process.platform === 'win32', timeout: 15000,
}, async () => {
  const root = mkdtempSync(join(tmpdir(), 'proof-caller-stall-'));
  const socketPath = join(root, 'witness');
  // The worker shares memory with the caller and runs its own event loop.
  const order = new Int32Array(new SharedArrayBuffer(4));
  const observer = new Worker(`
    const { parentPort, workerData: { socketPath, order } } = require('node:worker_threads');
    require('node:net').createServer(socket => {
      socket.once('close', () => {
        Atomics.compareExchange(order, 0, 0, 1);
        Atomics.notify(order, 0);
      });
      socket.resume();
      parentPort.postMessage('connected');
    }).listen(socketPath, () => parentPort.postMessage('listening'));
  `, { eval: true, workerData: { socketPath, order } });
  let child: ChildProcess | undefined;
  try {
    assert.equal((await once(observer, 'message'))[0], 'listening');
    const ready = AbortSignal.timeout(6000);
    const connected = once(observer, 'message', { signal: ready });
    const witness = `process.on('SIGTERM', () => {});
      require('node:net').connect(${JSON.stringify(socketPath)}).resume();`;
    const program = `require('node:child_process').spawn(process.execPath, ['-e', ${JSON.stringify(witness)}], {stdio:'ignore'});
      process.exit(0);`;
    const proof = spawnProof(process.execPath, ['-e', program], { cwd: root, env: {} });
    child = proof;
    const commands = proof.stdio[4];
    assert.ok(commands && 'write' in commands);
    const write = commands.write;
    // Keep the watchdog armed after the command exits and leaves its descendant.
    commands.write = (...args: unknown[]) => args[0] === '"finish"\n' || Reflect.apply(write, commands, args);
    const [receipt, [message]] = await Promise.all([
      once(proof, 'message', { signal: ready }), connected,
    ]);
    assert.equal(receipt[0], 'finished');
    assert.equal(message, 'connected');
    assert.equal(Atomics.load(order, 0), 0, 'the descendant must be alive when the caller stalls');

    const result = collectProof(proof, 0, 0);
    const wait = Atomics.wait(order, 0, 0, 5000);
    const marker = Atomics.compareExchange(order, 0, 0, 2);
    const closedBeforeResume = recordedBeforeResume(wait, marker);
    const outcome = await result;
    assert.equal(outcome.error?.message, 'bounded compilation/test timeout');
    assert.equal(proof.signalCode, 'SIGKILL');
    assert.equal(closedBeforeResume, true, 'the observer must record descendant close before the caller resumes');
  } finally {
    if (child && child.exitCode === null && child.signalCode === null) {
      signalProof(child, 'SIGKILL');
      if (child.connected) child.disconnect();
    }
    await observer.terminate();
    rmSync(root, { recursive: true, force: true });
  }
});

/** Hold the automatic completion request until the fixture explicitly forwards it. */
function holdFinish(commands: NodeJS.WritableStream): () => void {
  const write = commands.write;
  commands.write = (...args: unknown[]) => args[0] === '"finish"\n' || Reflect.apply(write, commands, args);
  return () => { Reflect.apply(write, commands, ['"finish"\n']); };
}

test('the grace fixture holds finish until explicitly forwarded', () => {
  const commands = new PassThrough();
  const events: string[] = [];
  commands.on('data', chunk => events.push(String(chunk).trim()));
  const forwardFinish = holdFinish(commands);
  commands.write('"SIGINT"\n');
  commands.write('"finish"\n');
  assert.deepEqual(events, ['"SIGINT"']);
  forwardFinish();
  assert.deepEqual(events, ['"SIGINT"', '"finish"']);
});

/** Poll for a fixture receipt until a single bounded deadline. */
async function waitForReceipt(observed: () => boolean | Promise<boolean>, timeoutMs: number): Promise<boolean> {
  const deadline = performance.now() + timeoutMs;
  while (!await observed()) {
    if (performance.now() >= deadline) return false;
    await delay(20);
  }
  return true;
}

test('the grace fixture stops polling when the TERM receipt is missing', async () => {
  let samples = 0;
  let released = false;
  try {
    assert.equal(await waitForReceipt(() => { samples++; return released; }, 25), false);
    const atTimeout = samples;
    await delay(40);
    assert.equal(samples, atTimeout, 'TERM polling must stop at its timeout');
  } finally {
    released = true;
  }
});

/** Give only the watchdog a fake clock, while leaving its group signals real. */
function graceClockPreload(root: string, clockPath: string): string {
  const preload = join(root, 'grace-clock.mjs');
  writeFileSync(preload, `import { connect } from 'node:net';
import { createInterface } from 'node:readline';

if (process.argv[2] === 'watchdog') {
  const clock = connect(${JSON.stringify(clockPath)});
  clock.on('error', () => {});
  let now = 0;
  const timers = [];
  Object.defineProperty(performance, 'now', { value: () => now });
  globalThis.setTimeout = (run, after) => {
    timers.push({ at: now + after, run });
    timers.sort((a, b) => a.at - b.at);
  };
  const send = process.send;
  process.send = (...args) => {
    if (args[0] === 'finish') clock.write('finish\\n');
    return send.apply(process, args);
  };
  // Acknowledge only after the real disconnect handler has run.
  process.once('disconnect', () => setImmediate(() => clock.write('disconnect\\n')));
  createInterface({ input: clock }).on('line', line => {
    now = Number(line);
    while (timers.length && timers[0].at <= now) timers.shift().run();
    setImmediate(() => clock.write('tick\\n'));
  });
}
`);
  return `--import=${pathToFileURL(preload).href}`;
}

test('accepted completion keeps the grace SIGKILL after the supervisor dies', {
  skip: process.platform === 'win32', timeout: 20000,
}, async () => {
  const root = mkdtempSync(join(tmpdir(), 'proof-grace-exit-'));
  const server = createServer();
  const clockServer = createServer();
  const socketPath = join(root, 'witness');
  const clockPath = join(root, 'clock');
  let witnessSocket: Socket | undefined;
  let clockSocket: Socket | undefined;
  let stopWatchdog: (() => void) | undefined;
  let child: ReturnType<typeof spawnProof> | undefined;
  try {
    server.listen(socketPath);
    clockServer.listen(clockPath);
    await Promise.all([once(server, 'listening'), once(clockServer, 'listening')]);
    const connected = new Promise<Socket>(resolve => server.once('connection', resolve));
    const clockConnected = new Promise<Socket>(resolve => clockServer.once('connection', resolve));
    const witness = `const socket = require('node:net').connect(${JSON.stringify(socketPath)});
      process.on('SIGTERM', () => socket.write('term'));
      socket.on('data', chunk => {
        if (String(chunk) === '?') socket.write('+');
        else process.exit(0);
      });
      setTimeout(() => socket.end('expired'), 8000);`;
    // Exit only when released, after the caller can stop the supervisor between
    // completion acceptance and the supervisor's own exit.
    const program = `require('node:child_process').spawn(process.execPath, ['-e', ${JSON.stringify(witness)}], {stdio:'ignore'});
      const check = setInterval(() => {
        if (require('node:fs').existsSync('release')) { clearInterval(check); process.exit(0); }
      }, 10);`;
    const proof = spawnProof(process.execPath, ['-e', program], {
      cwd: root, env: { NODE_OPTIONS: graceClockPreload(root, clockPath) },
    });
    child = proof;
    const stdio: readonly (NodeJS.ReadableStream | NodeJS.WritableStream | null | undefined)[] = child.stdio;
    const commands = stdio[4];
    const notices = stdio[5];
    if (!commands || !('write' in commands) || !notices || !('resume' in notices)) {
      throw new Error('proof control pipes missing');
    }
    stopWatchdog = () => { commands.write('"SIGKILL"\n', () => {}); };
    const ready = once(notices, 'data');
    notices.resume();
    const [witnessConnection, clock] = await Promise.race([Promise.all([connected, clockConnected]), delay(4000).then(() => {
      throw new Error('proof descendant or watchdog clock did not connect');
    })]);
    witnessSocket = witnessConnection;
    clockSocket = clock;
    assert.equal(String((await ready)[0]), 'ready\n');
    notices.on('data', () => {});
    const receipts = createInterface({ input: clock })[Symbol.asyncIterator]();
    const nextReceipt = async (): Promise<string | undefined> => {
      const receipt = await receipts.next();
      return receipt.done ? undefined : receipt.value;
    };
    let now = 0;
    const advance = (at: number) => {
      now = at;
      clock.write(`${at}\n`);
    };
    let observed = '';
    witnessSocket.setEncoding('utf8').on('data', (chunk: string) => { observed += chunk; });
    // Measure the socket close on its own event, independently of supervisor exit.
    const descendantClosed = new Promise<number>(resolve => witnessConnection.once('close', () => resolve(now)));
    const forwardFinish = holdFinish(commands);
    const finished = once(proof, 'message', { signal: AbortSignal.timeout(4000) });
    const timeoutMs = 10;
    const graceMs = 20;
    const earliestClose = timeoutMs + graceMs;
    commands.write(JSON.stringify({ timeoutMs, graceMs }) + '\n');
    writeFileSync(join(root, 'release'), '');
    assert.equal((await finished)[0], 'finished');
    assert.ok(proof.pid);
    assert.ok(proof.kill('SIGSTOP'));
    const inspect = promisify(execFile);
    const stopped = await waitForReceipt(async () => {
      const { stdout } = await inspect('ps', ['-o', 'stat=', '-p', String(proof.pid)], { timeout: 1000 });
      return stdout.trimStart().startsWith('T');
    }, 2500);
    assert.ok(stopped, 'supervisor must be stopped before forwarding completion');
    forwardFinish();
    assert.equal(await nextReceipt(), 'finish');
    advance(timeoutMs);
    assert.equal(await nextReceipt(), 'tick');
    const termed = await waitForReceipt(() => observed === 'term', 2500);
    assert.equal(termed, true, 'deadline must SIGTERM the descendant while the supervisor is stopped');
    assert.equal(child.exitCode, null);
    assert.equal(child.signalCode, null);
    const supervisorExit = once(child, 'exit', { signal: AbortSignal.timeout(1000) });
    assert.equal(child.kill('SIGKILL'), true);
    assert.deepEqual(await supervisorExit, [null, 'SIGKILL']);
    assert.equal(observed, 'term');
    // A watchdog killed during disconnect or the pre-grace tick cannot
    // acknowledge it. Leave the clock there so a queued close stays early.
    if (await nextReceipt() === 'disconnect') {
      advance(earliestClose - 1);
      if (await nextReceipt() === 'tick') {
        // A live response, not a snapshot of socket.destroyed, keeps a queued
        // close from being mistaken for a close that happened at the boundary.
        const reply = once(witnessConnection, 'data').then(([chunk]) => chunk === '+');
        witnessConnection.write('?', () => {});
        const alive = await Promise.race([reply, descendantClosed.then(() => false), delay(2200).then(() => false)]);
        assert.ok(alive, 'descendant must answer a liveness probe before grace ends');
        advance(earliestClose);
      }
    }
    const closedAt = await Promise.race([descendantClosed, delay(2200).then(() => undefined)]);
    assert.ok(closedAt !== undefined, 'the grace SIGKILL must still reap a TERM-resistant descendant');
    assert.ok(closedAt >= earliestClose,
      `descendant closed at ${closedAt}, before grace ended at ${earliestClose}`);
    assert.equal(observed, 'term+');
  } finally {
    witnessSocket?.end('stop');
    stopWatchdog?.();
    clockSocket?.destroy();
    if (child && child.exitCode === null && child.signalCode === null) {
      child.kill('SIGCONT');
      signalProof(child, 'SIGKILL');
      if (child.connected) child.disconnect();
    }
    server.close();
    clockServer.close();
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
