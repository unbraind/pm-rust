/** Context proof ownership: private Unix channels and Windows job handles, never registry PIDs. */
import { spawnSync, type ChildProcess } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { collectProof, spawnProof, type ProofIdentity } from './native-adapter-proof-process.mts';
import { windowsJob, windowsJobStop, windowsPowerShell } from './context-windows-job.mts';

type StartTime = (pid: number) => string | undefined;

/** Read the platform's process-generation stamp, failing closed when it is unavailable. */
export function processStartTime(pid: number): string | undefined {
  if (!Number.isSafeInteger(pid) || pid <= 0) return undefined;
  try {
    if (process.platform === 'linux') {
      const stat = readFileSync(`/proc/${pid}/stat`, 'utf8');
      // comm may itself contain spaces and closing parentheses. Field 22 is
      // starttime, counting from state (field 3) after the comm delimiter.
      const commEnd = stat.lastIndexOf(')');
      if (commEnd < 0) return undefined;
      const stamp = stat.slice(commEnd + 2).split(/\s+/)[19];
      return /^\d+$/.test(stamp ?? '') ? stamp : undefined;
    }
    if (process.platform === 'darwin') {
      const probe = spawnSync('/bin/ps', ['-p', String(pid), '-o', 'lstart='], {
        encoding: 'utf8', env: { ...process.env, LC_ALL: 'C' }, timeout: 5000,
      });
      return probe.status === 0 ? probe.stdout.trim() || undefined : undefined;
    }
    if (process.platform === 'win32') {
      const probe = spawnSync(windowsPowerShell(), ['-NoProfile', '-NonInteractive', '-Command',
        `([System.Diagnostics.Process]::GetProcessById(${pid})).StartTime.ToFileTimeUtc()`], {
        encoding: 'utf8', timeout: 5000, windowsHide: true,
      });
      const stamp = probe.stdout?.trim();
      return probe.status === 0 && /^\d+$/.test(stamp ?? '') ? stamp : undefined;
    }
  } catch { /* An absent or unreadable generation does not authorize signalling. */ }
  return undefined;
}

/** Snapshot at spawn and re-read before every direct signal; never adopt a later generation. */
export function bindProcessSignal(child: Pick<ChildProcess, 'pid' | 'exitCode' | 'signalCode' | 'kill'>,
  startTime: StartTime = processStartTime): ProofIdentity {
  const pid = child.pid;
  const original = pid === undefined ? undefined : startTime(pid);
  return {
    startedAt: original,
    signal(signal) {
      if (pid === undefined || child.exitCode !== null || child.signalCode !== null) return;
      if (original !== undefined && startTime(pid) === original) child.kill(signal);
    },
  };
}

/** Unix escalates through the bound channel or group zero, never through an external PID. */
function bindProofIdentity(child: ChildProcess): ProofIdentity {
  const checked = bindProcessSignal(child);
  if (process.platform === 'win32') return checked;
  // Closing this channel can only stop its original supervisor/watchdog, even
  // if the local process probe is unavailable. The watchdog signals its own group.
  return { ...checked, signal() { if (child.connected) child.disconnect(); } };
}

/** Own the command until its output is drained, preserving primary and cleanup diagnostics. */
export async function runContextProof(command: string, args: string[], options: { cwd: string; env: NodeJS.ProcessEnv },
  limits: { timeoutMs?: number; graceMs?: number; drainMs?: number; interrupt?: AbortSignal } = {}) {
  const windows = process.platform === 'win32';
  const marker = `pm-rust-context-proof-${randomUUID()}`;
  const invocation = windows ? windowsJob(command, args, marker) : { command, args };
  const child = spawnProof(invocation.command, invocation.args, { ...options, bindIdentity: bindProofIdentity });
  const result = await collectProof(child, limits.timeoutMs ?? 600_000, limits.graceMs ?? 1000,
    { drainMs: limits.drainMs ?? 5000, interrupt: limits.interrupt });
  let drained = result.status !== null && result.released === true;
  let cleanupDiagnostic: string | undefined;
  if (windows) {
    drained = result.stderr.includes(marker) && result.status !== null;
    if (!drained) {
      const terminate = windowsJobStop(marker);
      const stopped = spawnSync(terminate.command, terminate.args, { timeout: 12_000, encoding: 'utf8' });
      drained = result.status !== null && !stopped.error && stopped.status === 0;
      if (!drained) cleanupDiagnostic = stopped.error?.message || stopped.stderr?.trim() || 'Windows job termination not verified';
    }
  }
  const stderr = result.stderr.replace(marker, '');
  const messages = [result.error?.message, cleanupDiagnostic];
  if (!drained && !cleanupDiagnostic) messages.push('Proof descendant termination not verified');
  if (messages.some(Boolean) && stderr.trim()) messages.push(stderr.trim());
  const diagnostic = messages.filter(Boolean).join('\n');
  return { ...result, stderr, drained, error: diagnostic ? new Error(diagnostic) : undefined };
}
