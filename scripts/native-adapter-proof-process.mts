/** Private, per-invocation signalling for the repository's revert proofs. */
import { spawn, type ChildProcess } from 'node:child_process';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const supervisor = fileURLToPath(import.meta.url);
type ProofSignal = 'SIGINT' | 'SIGTERM' | 'SIGKILL';

type SignalHandle = Pick<ChildProcess, 'exitCode' | 'signalCode' | 'connected' | 'send' | 'kill'>;
interface ProofOutput extends SignalHandle, Pick<ChildProcess, 'stdout' | 'stderr'> {
  once(event: 'error', callback: (error: Error) => void): unknown;
  once(event: 'close', callback: (status: number | null) => void): unknown;
}

/** The POSIX supervisor is itself the detached group leader. */
export function spawnProof(command: string, args: string[], options: { cwd: string; env: NodeJS.ProcessEnv }) {
  if (process.platform === 'win32') {
    return spawn(command, args, { ...options, stdio: ['ignore', 'pipe', 'pipe'] });
  }
  const child = spawn(process.execPath, [supervisor, command, ...args], {
    ...options, detached: true, stdio: ['ignore', 'pipe', 'pipe', 'ipc'],
  });
  child.on('message', message => {
    if (typeof message === 'object' && message && 'spawnError' in message && typeof message.spawnError === 'string') {
      child.emit('error', new Error(message.spawnError));
    }
  });
  return child;
}

/** A disconnected channel cannot deliver to a later occupant of the same PID. */
export function signalProof(child: SignalHandle, request: ProofSignal | 'timeout'): void {
  if (child.exitCode !== null || child.signalCode !== null) return;
  if (process.platform === 'win32') {
    child.kill(request === 'timeout' ? 'SIGTERM' : request);
  } else if (child.connected) {
    // Exit can race the send. Its callback consumes a closed-channel error.
    child.send(request, () => {});
  }
}

/** Bound a proof's lifetime and diagnostic output, including pipes inherited by descendants. */
export function collectProof(child: ProofOutput,
  timeoutMs = 900_000, graceMs = 5_000): Promise<{
    status: number | null; stdout: string; stderr: string; error?: Error;
  }> {
  return new Promise(resolveResult => {
    const { stdout, stderr } = child;
    if (!stdout || !stderr) throw new Error('Proof diagnostics require piped stdout and stderr');
    const streams = { stdout, stderr };
    const output = { stdout: '', stderr: '' };
    let bytes = 0;
    let error: Error | undefined;
    let escalation: ReturnType<typeof setTimeout> | undefined;
    /** After a hard stop no more diagnostics can contribute to a proof. */
    const stop = (): void => {
      signalProof(child, 'SIGKILL');
      // A Windows descendant can hold the direct child's pipes past its exit.
      // On POSIX the supervisor owns both pipes and drains them up to its exit.
      if (process.platform === 'win32') {
        stdout.destroy();
        stderr.destroy();
      }
    };
    const timer = setTimeout(() => {
      error ??= new Error('bounded compilation/test timeout');
      signalProof(child, 'timeout');
      escalation = setTimeout(stop, graceMs);
    }, timeoutMs);
    for (const stream of ['stdout', 'stderr'] as const) {
      streams[stream].setEncoding('utf8').on('data', (chunk: string) => {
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
    child.once('error', (failure: Error) => { error ??= failure; });
    child.once('close', status => {
      clearTimeout(timer);
      clearTimeout(escalation);
      resolveResult({ status, ...output, error });
    });
  });
}

/** Forward signals from inside the owned group, keeping it alive while inherited pipes drain. */
function supervise(command: string, args: string[]): void {
  if (!process.send || process.pid <= 1 || process.platform === 'win32') throw new Error('A POSIX proof supervisor needs a private IPC channel');
  const work = spawn(command, args, { stdio: ['ignore', 'pipe', 'pipe'] });
  work.stdout.pipe(process.stdout);
  work.stderr.pipe(process.stderr);
  // Keep the leader available for escalation if a descendant ignores the first signal.
  const keepAlive = (): void => {};
  process.on('SIGINT', keepAlive);
  process.on('SIGTERM', keepAlive);
  const abandon = (): void => { process.kill(-process.pid, 'SIGKILL'); };
  process.once('disconnect', abandon);
  let awaitingEscalation = false;
  process.on('message', request => {
    if (request === 'timeout') awaitingEscalation = true;
    const signal = request === 'timeout' ? 'SIGTERM' : request;
    if (signal === 'SIGINT' || signal === 'SIGTERM' || signal === 'SIGKILL') process.kill(-process.pid, signal);
  });
  work.once('error', error => { process.send?.({ spawnError: error.message }); });
  work.once('close', (status, signal) => {
    // Descendants that closed both pipes can still be waiting out SIGTERM.
    if (awaitingEscalation) return;
    process.off('disconnect', abandon);
    process.disconnect?.();
    if (signal !== null) {
      process.off(signal, keepAlive);
      process.kill(process.pid, signal);
    } else {
      process.exitCode = status === null || status < 0 ? 1 : status;
    }
  });
}

if (process.argv[1] && resolve(process.argv[1]) === supervisor) {
  supervise(process.argv[2], process.argv.slice(3));
}
