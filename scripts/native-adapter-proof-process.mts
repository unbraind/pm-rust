/** Private, per-invocation signalling for the repository's revert proofs. */
import { spawn, type ChildProcess, type SpawnOptions } from 'node:child_process';
import { closeSync, writeSync } from 'node:fs';
import { resolve } from 'node:path';
import { createInterface } from 'node:readline';
import type { Readable, Writable } from 'node:stream';
import { fileURLToPath } from 'node:url';

const supervisor = fileURLToPath(import.meta.url);
type ProofSignal = 'SIGINT' | 'SIGTERM' | 'SIGKILL';

type SignalHandle = Pick<ChildProcess, 'exitCode' | 'signalCode' | 'connected' | 'send' | 'kill'>;
interface ProofOutput extends SignalHandle, Pick<ChildProcess, 'stdout' | 'stderr'> {
  once(event: 'error', callback: (error: Error) => void): unknown;
  once(event: 'close', callback: (status: number | null) => void): unknown;
}
type Deadline = { timeoutMs: number; graceMs: number };
type GuardRequest = ProofSignal | 'finish' | Deadline;
interface ProofControl {
  ready: boolean;
  timedOut: boolean;
  noticeLost: boolean;
  stopRequested: boolean;
  deadline?: number;
  send(request: GuardRequest): void;
}

interface ProofLaunch {
  control?: ProofControl;
  error?: Error;
  pipesError?: Error;
}
type SpawnChild = (command: string, args: string[], options: SpawnOptions) => ChildProcess;

const launches = new WeakMap<SignalHandle, ProofLaunch>();
const timeoutMessage = 'bounded compilation/test timeout';

/** Connect the caller directly to a watchdog inside the proof's detached POSIX group. */
export function spawnProof(command: string, args: string[], options: { cwd: string; env: NodeJS.ProcessEnv },
  spawnChild: SpawnChild = spawn): ChildProcess {
  const windows = process.platform === 'win32';
  const child = windows
    ? spawnChild(command, args, { ...options, stdio: ['ignore', 'pipe', 'pipe'] })
    : spawnChild(process.execPath, [supervisor, 'supervise', command, ...args], {
      ...options, detached: true, stdio: ['ignore', 'pipe', 'pipe', 'ipc', 'pipe', 'pipe'],
    });
  const launch: ProofLaunch = {};
  // Node can queue an EMFILE or ENFILE error before populating stdio.
  child.on('error', error => { launch.error ??= error; });
  launches.set(child, launch);
  if (windows) return child;
  const stdio: readonly (Readable | Writable | null | undefined)[] | undefined = child.stdio;
  const commands = stdio?.[4];
  const notices = stdio?.[5];
  if (!commands || !('write' in commands) || !notices || !('read' in notices)) {
    launch.pipesError = new Error('Proof watchdog requires command and notice pipes');
    if (child.connected) child.disconnect();
    return child;
  }
  const control: ProofControl = {
    ready: false,
    timedOut: false,
    noticeLost: false,
    stopRequested: false,
    send(request) { commands.write(JSON.stringify(request) + '\n', () => {}); },
  };
  launch.control = control;
  commands.on('error', () => {});
  createInterface({ input: notices }).on('line', notice => {
    if (notice === 'ready') control.ready = true;
    if (notice === 'timeout') control.timedOut = true;
  });
  // Bun reports a deliberately destroyed pipe as ended as well as closed.
  notices.once('close', () => {
    control.noticeLost = !notices.readableEnded || (child.exitCode === null && child.signalCode === null);
  });
  child.on('message', message => {
    if (message === 'finished' && (control.deadline === undefined || performance.now() < control.deadline)) {
      control.send('finish');
    }
    if (typeof message === 'object' && message && 'spawnError' in message && typeof message.spawnError === 'string') {
      child.emit('error', new Error(message.spawnError));
    }
  });
  return child;
}

/** A disconnected channel cannot deliver to a later occupant of the same PID. */
export function signalProof(child: SignalHandle, request: ProofSignal): void {
  if (child.exitCode !== null || child.signalCode !== null) return;
  if (process.platform === 'win32') {
    child.kill(request);
  } else {
    const control = launches.get(child)?.control;
    if (control) {
      if (request === 'SIGKILL') control.stopRequested = true;
      control.send(request);
    } else if (child.connected) {
      // Exit can race the send. Its callback consumes a closed-channel error.
      child.send(request, () => {});
    }
  }
}

/** Bound a proof's lifetime and diagnostic output, including pipes inherited by descendants. */
export function collectProof(child: ProofOutput,
  timeoutMs = 900_000, graceMs = 5_000): Promise<{
    status: number | null; stdout: string; stderr: string; error?: Error;
  }> {
  return new Promise(resolveResult => {
    const launch = launches.get(child);
    const control = launch?.control;
    const output = { stdout: '', stderr: '' };
    let bytes = 0;
    let error = launch?.error;
    let pipesError = launch?.pipesError;
    let timer: ReturnType<typeof setTimeout>;
    let escalation: ReturnType<typeof setTimeout> | undefined;
    child.once('error', failure => { error ??= failure; });
    child.once('close', status => {
      clearTimeout(timer);
      clearTimeout(escalation);
      // The watchdog kills its group if its notice is lost. For that path the
      // caller still has the deadline, final signal and its own stop requests.
      if (control?.timedOut || (control?.noticeLost && !control.stopRequested && child.signalCode === 'SIGKILL' &&
        control.deadline !== undefined && performance.now() >= control.deadline)) {
        error ??= new Error(timeoutMessage);
      }
      resolveResult({ status, ...output, error: error ?? pipesError });
    });
    const { stdout, stderr } = child;
    if (!stdout || !stderr) pipesError ??= new Error('Proof diagnostics require piped stdout and stderr');
    const streams = { stdout, stderr };
    /** After a hard stop no more diagnostics can contribute to a proof. */
    const stop = (): void => {
      signalProof(child, 'SIGKILL');
      // A Windows descendant can hold the direct child's pipes past its exit.
      // On POSIX the supervisor owns both pipes and drains them up to its exit.
      if (process.platform === 'win32') {
        stdout?.destroy();
        stderr?.destroy();
      }
    };
    if (control) {
      control.deadline = performance.now() + timeoutMs;
      control.send({ timeoutMs, graceMs });
      timer = setTimeout(() => {
        // The supervisor cannot launch work until the watchdog is in the group.
        // If readiness has not arrived, the child handle is sufficient. An
        // already launched watchdog will also receive the supervisor's EOF.
        if (control.ready || child.exitCode !== null || child.signalCode !== null) return;
        error ??= new Error(timeoutMessage);
        child.kill('SIGKILL');
      }, timeoutMs + graceMs);
    } else {
      timer = setTimeout(() => {
        error ??= new Error(timeoutMessage);
        signalProof(child, 'SIGTERM');
        escalation = setTimeout(stop, graceMs);
      }, timeoutMs);
    }
    for (const stream of ['stdout', 'stderr'] as const) {
      streams[stream]?.setEncoding('utf8').on('data', (chunk: string) => {
        if (bytes > 2_097_152) return;
        bytes += Buffer.byteLength(chunk);
        if (bytes > 2_097_152) {
          error ??= new Error('diagnostic byte ceiling');
          stop();
        } else {
          output[stream] += chunk;
        }
      });
    }
  });
}

/** Launch the command only after a separate watchdog has joined the same group. */
function supervise(command: string, args: string[]): void {
  const keepAlive = (): void => {};
  process.on('SIGINT', keepAlive);
  process.on('SIGTERM', keepAlive);
  const abandon = (): void => { process.kill(0, 'SIGKILL'); };
  const guard = spawn(process.execPath, [supervisor, 'watchdog'], { stdio: [4, 5, 'inherit', 'ipc'] });
  let callerDisconnected = false;
  const forwardCallerDisconnect = (): void => {
    if (guard.connected) guard.send('caller-disconnected', () => {});
  };
  process.once('disconnect', () => {
    callerDisconnected = true;
    // Once started, the guard owns the deadline and any grace already in progress.
    if (guard.pid === undefined) abandon();
    else forwardCallerDisconnect();
  });
  closeSync(4);
  closeSync(5);
  let released = false;
  let outcome: { status: number | null; signal: NodeJS.Signals | null } | undefined;
  guard.on('message', message => {
    if (message === 'ready') {
      if (callerDisconnected) {
        // A disconnect can arrive while the guard IPC channel is starting.
        forwardCallerDisconnect();
        return;
      }
      const work = spawn(command, args, { stdio: ['ignore', 'pipe', 'pipe'] });
      work.stdout.pipe(process.stdout);
      work.stderr.pipe(process.stderr);
      work.once('error', error => { process.send?.({ spawnError: error.message }, () => {}); });
      work.once('close', (status, signal) => {
        outcome = { status, signal };
        process.send?.('finished', () => {});
      });
    } else if (message === 'finish' && outcome) {
      const { status, signal } = outcome;
      released = true;
      // Flush the forwarded diagnostics before exiting. Keep the watchdog
      // connected until then, including when a diagnostic pipe is backlogged.
      void Promise.all([process.stdout, process.stderr].map(stream =>
        new Promise<void>(done => stream.write('', () => done())))).then(() => {
        process.exitCode = status === null || status < 0 ? 1 : status;
        if (signal !== null) {
          process.off(signal, keepAlive);
          process.kill(process.pid, signal);
        }
        process.exit();
      });
    }
  });
  guard.once('error', error => {
    process.send?.({ spawnError: error.message }, () => process.exit(1));
  });
  guard.once('exit', () => { if (!released) abandon(); });
}

/** Issue signals from inside the group without depending on the supervisor's event loop. */
function watchdog(): void {
  const keepAlive = (): void => {};
  process.on('SIGINT', keepAlive);
  process.on('SIGTERM', keepAlive);
  const hardStop = (): void => { process.kill(0, 'SIGKILL'); };
  /** Losing the caller's notice pipe must never prevent group cleanup. */
  const notify = (notice: string): boolean => {
    try { writeSync(1, notice + '\n'); }
    catch {
      hardStop();
      return false;
    }
    return true;
  };
  let finished = false;
  let timedOut = false;
  let deadline = Infinity;
  let graceMs = 0;
  const expire = (): void => {
    if (timedOut) return;
    timedOut = true;
    if (!notify('timeout')) return;
    process.kill(0, 'SIGTERM');
    setTimeout(hardStop, graceMs);
  };
  // Disconnect or EOF can arrive before an overdue timer callback. Once the
  // deadline passes, keep the watchdog alive for the full TERM-to-KILL grace.
  const onCallerGone = (callerDisconnected = false): void => {
    if (performance.now() >= deadline) expire();
    if (timedOut) return;
    if (finished && !callerDisconnected) process.exit(0);
    hardStop();
  };
  process.once('disconnect', onCallerGone);
  process.on('message', message => {
    if (message === 'caller-disconnected') onCallerGone(true);
  });
  const requests = createInterface({ input: process.stdin });
  requests.once('close', onCallerGone);
  requests.on('line', line => {
    const request = JSON.parse(line) as GuardRequest;
    if (typeof request === 'object') {
      deadline = performance.now() + request.timeoutMs;
      graceMs = request.graceMs;
      setTimeout(expire, request.timeoutMs);
    } else if (request === 'finish') {
      if (performance.now() >= deadline) expire();
      if (!timedOut) {
        finished = true;
        process.send?.('finish', () => {});
      }
    } else if (request === 'SIGINT' || request === 'SIGTERM' || request === 'SIGKILL') {
      process.kill(0, request);
    }
  });
  if (notify('ready')) process.send?.('ready', () => {});
}

if (process.argv[1] && resolve(process.argv[1]) === supervisor) {
  if (!process.send || process.pid <= 1 || process.platform === 'win32') throw new Error('A POSIX proof needs a private IPC channel');
  if (process.argv[2] === 'watchdog') watchdog();
  else if (process.argv[2] === 'supervise') supervise(process.argv[3], process.argv.slice(4));
}
