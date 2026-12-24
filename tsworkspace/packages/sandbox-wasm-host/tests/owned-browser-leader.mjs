import { execFileSync, spawn, spawnSync } from 'node:child_process';
import { closeSync } from 'node:fs';
import { setTimeout as delay } from 'node:timers/promises';

const [stdioMode, executable, ...args] = process.argv.slice(2);
let settled = false;
let aborting = false;
const terminateGraceMs = 5000;
const killGraceMs = 2000;
process.on('SIGTERM', () => {});
const lease = setInterval(() => {}, 1000);
process.on('message', (message) => {
  if (message?.event === 'release-leader' && settled && !aborting) {
    clearInterval(lease);
    process.exit(0);
  }
});
const debuggingPipe = stdioMode === 'debugging-pipe';
const child = spawn(executable, args, { stdio: debuggingPipe ? ['ignore', 'ignore', 'ignore', 3, 4] : 'ignore' });
if (debuggingPipe) {
  // Only the browser should hold its ends of the debugging transport.
  closeSync(3);
  closeSync(4);
}
child.once('error', (error) => {
  settled = true;
  process.send?.({ event: 'browser-spawn-error', code: error.code }, () => {});
});
child.once('exit', (code, signal) => {
  settled = true;
  process.send?.({ event: 'browser-exit', code, signal }, () => {});
});

function psEnv() {
  return {
    ...process.env,
    LC_ALL: 'C',
    ...(process.platform === 'darwin' ? { COMMAND_MODE: 'unix2003' } : {}),
  };
}

function ownsProcessGroup() {
  if (process.platform === 'win32') return false;
  try {
    const pgid = Number(
      execFileSync('/bin/ps', ['-o', 'pgid=', '-p', String(process.pid)], {
        encoding: 'utf8',
        timeout: 500,
        killSignal: 'SIGKILL',
        stdio: ['ignore', 'pipe', 'pipe'],
        env: psEnv(),
      }).trim(),
    );
    return pgid === process.pid;
  } catch {
    return false;
  }
}

function ownGroupDrained() {
  const group = process.pid;
  const darwin = process.platform === 'darwin';
  const { status, stdout } = spawnSync(
    '/bin/ps',
    darwin ? ['-g', String(group), '-o', 'pid=,pgid='] : ['-axo', 'pid=,pgid='],
    {
      // A process-table probe in the browser group would count itself.
      detached: true,
      encoding: 'utf8',
      timeout: 500,
      killSignal: 'SIGKILL',
      maxBuffer: 4 << 20,
      stdio: ['ignore', 'pipe', 'pipe'],
      env: psEnv(),
    },
  );
  if (status !== 0) return false;
  const members = [];
  for (const line of stdout.split('\n')) {
    const match = /^\s*(\d+)\s+(\d+)\s*$/.exec(line);
    if (match && Number(match[2]) === group) members.push(Number(match[1]));
  }
  return members.length === 1 && members[0] === group;
}

function signalOwned(signal, group) {
  if (group) {
    try {
      process.kill(-process.pid, signal);
    } catch (error) {
      if (error.code !== 'ESRCH') throw error;
    }
    return;
  }
  if (!settled && child.pid) child.kill(signal);
}

async function waitForDrain(group, graceMs) {
  const deadline = performance.now() + graceMs;
  do {
    if (group ? ownGroupDrained() : settled) return true;
    await delay(Math.min(25, Math.max(0, deadline - performance.now())));
  } while (performance.now() < deadline);
  return false;
}

async function abortAfterIpcLoss() {
  if (aborting) return;
  aborting = true;
  const group = ownsProcessGroup();
  signalOwned('SIGTERM', group);
  if (await waitForDrain(group, terminateGraceMs)) process.exit(0);
  signalOwned('SIGKILL', group);
  // Group SIGKILL includes this leader. Only the direct-child fallback can wait.
  process.exit(!group && (await waitForDrain(group, killGraceMs)) ? 0 : 1);
}

if (process.platform !== 'win32' && typeof process.disconnect === 'function') {
  process.once('disconnect', () => abortAfterIpcLoss().catch(() => process.exit(1)));
}
