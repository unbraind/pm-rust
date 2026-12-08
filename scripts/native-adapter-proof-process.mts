/** Private, per-invocation signalling for the repository's revert proofs. */
import { spawn, type ChildProcess, type SpawnOptions } from 'node:child_process';
import { closeSync, writeSync } from 'node:fs';
import { resolve } from 'node:path';
import { createInterface } from 'node:readline';
import type { Readable, Writable } from 'node:stream';
import { fileURLToPath } from 'node:url';

const supervisor = fileURLToPath(import.meta.url);
type ProofSignal = 'SIGINT' | 'SIGTERM' | 'SIGKILL';

/** A spawn-time identity and its bound delivery mechanism. */
export interface ProofIdentity {
  readonly startedAt?: string;
  signal(request: ProofSignal): void;
}

type SignalHandle = Pick<ChildProcess, 'exitCode' | 'signalCode' | 'connected' | 'send' | 'kill'>;
interface ProofOutput extends SignalHandle, Pick<ChildProcess, 'stdout' | 'stderr'> {
  once(event: 'error', callback: (error: Error) => void): unknown;
  once(event: 'close', callback: (status: number | null) => void): unknown;
}
type Deadline = { timeoutMs: number; graceMs: number };
type GuardRequest = ProofSignal | 'finish' | 'release' | Deadline;
interface ProofControl {
  ready: boolean;
  timedOut: boolean;
  noticeLost: boolean;
  stopRequested: boolean;
  released: boolean;
  deadline?: number;
  send(request: GuardRequest): void;
}

interface ProofLaunch {
  control?: ProofControl;
  error?: Error;
  pipesError?: Error;
  identity?: ProofIdentity;
  abandon?: () => void;
}
type SpawnChild = (command: string, args: string[], options: SpawnOptions) => ChildProcess;

const launches = new WeakMap<SignalHandle, ProofLaunch>();
const timeoutMessage = 'bounded compilation/test timeout';

/** Connect the caller directly to a watchdog inside the proof's detached POSIX group. */
export function spawnProof(command: string, args: string[], options: { cwd: string; env: NodeJS.ProcessEnv; bindIdentity?: (child: ChildProcess) => ProofIdentity },
  spawnChild: SpawnChild = spawn): ChildProcess {
  const { bindIdentity, ...spawnOptions } = options;
  const windows = process.platform === 'win32';
  const child = windows
    ? spawnChild(command, args, { ...spawnOptions, stdio: ['ignore', 'pipe', 'pipe'] })
    : spawnChild(process.execPath, [supervisor, 'supervise', command, ...args], {
      ...spawnOptions, detached: true, stdio: ['ignore', 'pipe', 'pipe', 'ipc', 'pipe', 'pipe'],
    });
  const launch: ProofLaunch = {
    identity: bindIdentity?.(child),
    abandon() {
      if (child.connected) child.disconnect();
      for (const pipe of child.stdio?.slice(3) ?? []) pipe?.destroy();
      child.unref();
    },
  };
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
    released: false,
    send(request) { commands.write(JSON.stringify(request) + '\n', () => {}); },
  };
  launch.control = control;
  commands.on('error', () => {});
  createInterface({ input: notices }).on('line', notice => {
    if (notice === 'ready') control.ready = true;
    if (notice === 'timeout') control.timedOut = true;
    if (notice === 'released') control.released = true;
  });
  // Bun reports a deliberately destroyed pipe as ended as well as closed.
  notices.once('close', () => {
    control.noticeLost = !control.released &&
      (!notices.readableEnded || (child.exitCode === null && child.signalCode === null));
  });
  child.on('message', message => {
    if (message === 'finished' && (control.deadline === undefined || performance.now() < control.deadline)) {
      control.send('finish');
    }
    if (message === 'drained') control.send('release');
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
    directSignal(child, request);
  } else {
    const control = launches.get(child)?.control;
    if (control) {
      if (request === 'SIGKILL') control.stopRequested = true;
      control.send(request);
    } else if (launches.get(child)?.identity) {
      directSignal(child, request);
    } else if (child.connected) {
      // Exit can race the send. Its callback consumes a closed-channel error.
      child.send(request, () => {});
    }
  }
}

/** Route a direct stop through the caller's ownership guard when supplied. */
function directSignal(child: SignalHandle, request: ProofSignal): void {
  const guarded = launches.get(child)?.identity;
  if (guarded) guarded.signal(request);
  else child.kill(request);
}

/** Bound a proof's lifetime and diagnostic output, including pipes inherited by descendants. */
export function collectProof(child: ProofOutput,
  timeoutMs = 900_000, graceMs = 5_000, bounded?: { drainMs: number; interrupt?: AbortSignal }): Promise<{
    status: number | null; stdout: string; stderr: string; error?: Error; released?: boolean;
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
    let hardDeadline: ReturnType<typeof setTimeout> | undefined;
    let settled = false;
    /** Resolve at most once and keep the first failure, including one set during output drain. */
    const finish = (status: number | null): void => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      clearTimeout(escalation);
      clearTimeout(hardDeadline);
      bounded?.interrupt?.removeEventListener('abort', interrupt);
      resolveResult({ status, ...output, error: error ?? pipesError, ...(bounded && { released: control?.released === true }) });
    };
    child.once('error', failure => { error ??= failure; });
    child.once('close', status => {
      // The watchdog kills its group if its notice is lost. For that path the
      // caller still has the deadline, final signal and its own stop requests.
      if (control?.timedOut || (control?.noticeLost && !control.stopRequested && child.signalCode === 'SIGKILL' &&
        control.deadline !== undefined && performance.now() >= control.deadline)) {
        error ??= new Error(timeoutMessage);
      }
      finish(status);
    });
    const { stdout, stderr } = child;
    if (!stdout || !stderr) pipesError ??= new Error('Proof diagnostics require piped stdout and stderr');
    const streams = { stdout, stderr };
    /** Capture synchronous stop failures without dropping the first diagnostic or the drain deadline. */
    const requestStop = (signal: ProofSignal, direct = false): void => {
      try { (direct ? directSignal : signalProof)(child, signal); }
      catch (failure) { error ??= failure instanceof Error ? failure : new Error(String(failure)); }
    };
    /** Ask for a hard stop and leave the diagnosis pipes open only for the drain window. */
    const stop = (): void => {
      if (bounded && hardDeadline === undefined) {
        hardDeadline = setTimeout(() => {
          stdout?.destroy();
          stderr?.destroy();
          launch?.abandon?.();
          finish(null);
        }, bounded.drainMs);
      }
      requestStop('SIGKILL');
      // A Windows descendant can hold the direct child's pipes past its exit.
      // On POSIX the supervisor owns both pipes and drains them up to its exit.
      if (!bounded && process.platform === 'win32') {
        stdout?.destroy();
        stderr?.destroy();
      }
    };
    /** Treat caller interruption as a stop even if the child never emits close. */
    const interrupt = (): void => {
      error ??= new Error('Context proof interrupted');
      stop();
    };
    if (control) {
      control.deadline = performance.now() + timeoutMs;
      control.send({ timeoutMs, graceMs });
      timer = setTimeout(() => {
        // The supervisor cannot launch work until the watchdog is in the group.
        // If readiness has not arrived, the child handle is sufficient. An
        // already launched watchdog will also receive the supervisor's EOF.
        if (bounded) {
          error ??= new Error(timeoutMessage);
          stop();
        }
        if (control.ready || child.exitCode !== null || child.signalCode !== null) return;
        error ??= new Error(timeoutMessage);
        requestStop('SIGKILL', true);
      }, timeoutMs + graceMs);
    } else {
      timer = setTimeout(() => {
        error ??= new Error(timeoutMessage);
        requestStop('SIGTERM');
        escalation = setTimeout(stop, graceMs);
      }, timeoutMs);
    }
    bounded?.interrupt?.addEventListener('abort', interrupt, { once: true });
    if (bounded?.interrupt?.aborted) interrupt();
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

/** An unexpected watchdog exit transfers cleanup back to the supervisor. */
export function monitorProofWatchdog(guard: Pick<ChildProcess, 'on' | 'once'>,
  complete: () => void, abandon: () => void): void {
  let graceMs: number | undefined;
  guard.on('message', message => {
    if (typeof message === 'object' && message && 'graceMs' in message && typeof message.graceMs === 'number') {
      graceMs = message.graceMs;
    }
  });
  // Close follows IPC delivery, so an unexpected exit cannot overtake the grace notice.
  guard.once('close', code => {
    if (code === 0) complete();
    else if (graceMs === undefined) abandon();
    else setTimeout(abandon, graceMs);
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
  let outcome: { status: number | null; signal: NodeJS.Signals | null } | undefined;
  monitorProofWatchdog(guard, () => {
    if (!outcome) return abandon();
    const { status, signal } = outcome;
    process.exitCode = status === null || status < 0 ? 1 : status;
    if (signal !== null) {
      process.off(signal, keepAlive);
      process.kill(process.pid, signal);
    }
    process.exit();
  }, abandon);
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
      // Only a live caller can release the watchdog after diagnostics drain.
      void Promise.all([process.stdout, process.stderr].map(stream =>
        new Promise<void>(done => stream.write('', () => done())))).then(() => {
        process.send?.('drained', () => {});
      });
    }
  });
  guard.once('error', error => {
    process.send?.({ spawnError: error.message }, () => process.exit(1));
  });
}

interface WatchdogIO {
  now(): number;
  schedule(callback: () => void, delay: number): void;
  signalGroup(signal: ProofSignal): void;
  notify(notice: string): boolean;
  send(message: string | { graceMs: number }): void;
  release(): void;
}

/** EOF and both IPC disconnects are caller loss until the caller explicitly releases. */
export function watchProof(commands: Readable, io: WatchdogIO): () => void {
  let phase: 'running' | 'grace' | 'settled' = 'running';
  let completed = false;
  let deadline = Infinity;
  let graceMs = 0;
  const hardStop = (): void => {
    phase = 'settled';
    io.signalGroup('SIGKILL');
  };
  const decide = (event: ProofSignal | 'deadline' | 'caller-gone' | 'finish' | 'release'): void => {
    if (phase === 'settled') return;
    if (event === 'SIGKILL') return hardStop();
    if (event === 'SIGINT' || event === 'SIGTERM') return io.signalGroup(event);
    // EOF or IPC disconnect can be delivered before an overdue deadline callback.
    if (phase === 'running' && (event === 'deadline' || io.now() >= deadline)) {
      if (!io.notify('timeout')) return hardStop();
      phase = 'grace';
      io.send({ graceMs });
      io.signalGroup('SIGTERM');
      io.schedule(() => decide('SIGKILL'), graceMs);
    }
    if (phase === 'grace') return;
    if (event === 'caller-gone') hardStop();
    if (event === 'finish' && !completed) {
      completed = true;
      io.send('finish');
    }
    if (event === 'release' && completed) {
      phase = 'settled';
      io.notify('released');
      io.release();
    }
  };
  const onCallerGone = () => decide('caller-gone');
  const requests = createInterface({ input: commands });
  requests.once('close', onCallerGone);
  requests.on('line', line => {
    const request = JSON.parse(line) as GuardRequest;
    if (typeof request === 'object') {
      deadline = io.now() + request.timeoutMs;
      graceMs = request.graceMs;
      io.schedule(() => decide('deadline'), request.timeoutMs);
    } else {
      decide(request);
    }
  });
  if (io.notify('ready')) io.send('ready');
  else hardStop();
  return onCallerGone;
}

/** Issue signals from inside the group without depending on the supervisor's event loop. */
function watchdog(): void {
  const keepAlive = (): void => {};
  process.on('SIGINT', keepAlive);
  process.on('SIGTERM', keepAlive);
  process.exitCode = 1;
  const onCallerGone = watchProof(process.stdin, {
    now: () => performance.now(),
    schedule: setTimeout,
    signalGroup: signal => { process.kill(0, signal); },
    notify: notice => {
      try { writeSync(1, notice + '\n'); }
      catch { return false; }
      return true;
    },
    send: message => { process.send?.(message, () => {}); },
    release: () => process.exit(0),
  });
  process.once('disconnect', onCallerGone);
  process.on('message', message => {
    if (message === 'caller-disconnected') onCallerGone();
  });
}

if (process.argv[1] && resolve(process.argv[1]) === supervisor) {
  if (!process.send || process.pid <= 1 || process.platform === 'win32') throw new Error('A POSIX proof needs a private IPC channel');
  if (process.argv[2] === 'watchdog') watchdog();
  else if (process.argv[2] === 'supervise') supervise(process.argv[3], process.argv.slice(4));
}
