import assert from 'node:assert/strict';
import childProcess from 'node:child_process';
import { EventEmitter } from 'node:events';
import { syncBuiltinESMExports } from 'node:module';
import test from 'node:test';

import { OwnedBrowserProcess } from './owned-browser-process.js';
const fields = 'pid=,ppid=,pgid=,state=,lstart=,comm=';
const pid = 42042;
const own = `${pid} 1 ${pid} Ss Mon Nov 30 07:00:00 2026 /synthetic/owned\n`;
async function boundary(platform, check) {
  const originalSpawn = childProcess.spawn,
    originalExec = childProcess.execFileSync,
    originalKill = process.kill,
    originalMode = process.env.COMMAND_MODE;
  const child = new EventEmitter();
  Object.assign(child, { pid, exitCode: null, signalCode: null });
  let alive = true;
  let mode = 'valid';
  let sentinel;
  const calls = [];
  const events = [];
  childProcess.spawn = () => child;
  childProcess.execFileSync = (command, args, options) => {
    calls.push({
      command,
      args,
      timeout: options.timeout,
      maxBuffer: options.maxBuffer,
      locale: options.env.LC_ALL,
      commandMode: options.env.COMMAND_MODE,
    });
    if (mode === 'error') throw sentinel;
    return own + '42043 1 42043 S Mon Nov 30 07:00:00 2026 /synthetic/foreign\n';
  };
  process.kill = (target, signal) => {
    assert.equal(target, -pid);
    if (signal === 0) {
      if (!alive) {
        const error = new Error('synthetic absent');
        error.code = 'ESRCH';
        throw error;
      }
      return true;
    }
    alive = false;
    child.signalCode = signal;
    queueMicrotask(() => {
      child.emit('exit', null, signal);
      child.emit('close', null, signal);
    });
    return true;
  };
  process.env.COMMAND_MODE = 'legacy';
  syncBuiltinESMExports();
  let owned;
  try {
    owned = new OwnedBrowserProcess('/synthetic/never-spawned', [], {
      platform,
      custodyPath: null,
      onCustody: (event) => events.push(event),
    });
    await check({
      owned,
      calls,
      events,
      setError: (error) => {
        mode = 'error';
        sentinel = error;
      },
    });
  } finally {
    alive = false;
    child.emit('close', null, null);
    try {
      await owned?.stop();
    } catch {}
    childProcess.spawn = originalSpawn;
    childProcess.execFileSync = originalExec;
    process.kill = originalKill;
    if (originalMode === undefined) delete process.env.COMMAND_MODE;
    else process.env.COMMAND_MODE = originalMode;
    syncBuiltinESMExports();
  }
}
const noMatch = () =>
  Object.assign(new Error('synthetic ps status'), {
    status: 1,
    signal: null,
    stdout: Buffer.alloc(0),
    stderr: Buffer.alloc(0),
  });
test('Darwin uses only group selection and the exact fields within original resource bounds', () =>
  boundary('darwin', ({ owned, calls }) => {
    assert.deepEqual(
      owned.capture().map((member) => member.pid),
      [pid],
    );
    assert.ok(calls.length >= 2);
    for (const call of calls) {
      assert.equal(call.command, '/bin/ps');
      assert.deepEqual(call.args, ['-g', String(pid), '-o', fields]);
      assert.equal(call.timeout, 500);
      assert.equal(call.maxBuffer, 4194304);
      assert.equal(call.locale, 'C');
      assert.equal(call.commandMode, 'unix2003');
    }
  }));
test('Linux keeps the global selector and inherited compatibility environment', () =>
  boundary('linux', ({ owned, calls }) => {
    assert.deepEqual(
      owned.capture().map((member) => member.pid),
      [pid],
    );
    for (const call of calls) {
      assert.deepEqual(call.args, ['-axo', fields]);
      assert.equal(call.timeout, 500);
      assert.equal(call.commandMode, 'legacy');
    }
  }));
test('Darwin silent no-match is empty metadata and cannot prove absence or authorize a signal', () =>
  boundary('darwin', ({ owned, setError, events }) => {
    setError(noMatch());
    assert.throws(
      () => owned.capture(),
      (error) => error.kind === 'unverified-group-identity',
    );
    assert.ok(!events.some((event) => event.event === 'group-absent' || event.event === 'group-signal'));
  }));
for (const [label, platform, changes] of [
  ['permission error', 'darwin', { stderr: Buffer.from('Operation not permitted') }],
  ['partial output', 'darwin', { stdout: Buffer.from(own) }],
  ['timeout', 'darwin', { status: null, signal: 'SIGTERM', code: 'ETIMEDOUT' }],
  ['Linux silent status1', 'linux', {}],
])
  test(label + ' remains an error', () =>
    boundary(platform, ({ owned, setError }) => {
      const error = Object.assign(noMatch(), changes);
      setError(error);
      assert.throws(
        () => owned.capture(),
        (actual) => actual === error,
      );
    }),
  );
