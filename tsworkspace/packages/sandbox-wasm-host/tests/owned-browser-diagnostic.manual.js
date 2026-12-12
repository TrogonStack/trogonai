import assert from 'node:assert/strict';
import childProcess from 'node:child_process';
import { createHash } from 'node:crypto';
import { once } from 'node:events';
import { appendFileSync, openSync, writeSync } from 'node:fs';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { syncBuiltinESMExports } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';

import { nodeCommand } from './owned-browser-node-command.js';
import { OwnedBrowserProcess } from './owned-browser-process.js';

const output = process.env.TEST_UNDECLARED_OUTPUTS_DIR;
const evidence = output ? openSync(join(output, 'owned-browser-diagnostic.jsonl'), 'wx', 0o600) : undefined;
let written = 0;
function report(event) {
  const line = JSON.stringify(event) + '\n';
  if (written + Buffer.byteLength(line) > 65536) return;
  written += Buffer.byteLength(line);
  writeSync(1, line);
  if (evidence !== undefined) appendFileSync(evidence, line);
}
function errorReceipt(error) {
  const stderr = Buffer.from(error.stderr ?? '');
  const stdout = Buffer.from(error.stdout ?? '');
  return {
    name: error.name,
    kind: error.kind,
    code: error.code,
    status: error.status,
    signal: error.signal,
    stdoutBytes: stdout.length,
    stderrBytes: stderr.length,
    stderrSha256: createHash('sha256').update(stderr).digest('hex'),
    stderrCategory: /permission|permitted/i.test(stderr.toString()) ? 'permission-denied' : 'other',
  };
}
const deadline = setTimeout(() => {
  report({ event: 'diagnostic-deadline', milliseconds: 15000 });
  process.exit(124);
}, 15000);
deadline.unref();

test('diagnose the first owned browser parent-exit case', { timeout: 12000 }, async (t) => {
  const directory = await mkdtemp(join(tmpdir(), 'owned-browser-diagnostic-'));
  const events = [];
  const originalExec = childProcess.execFileSync;
  const originalSpawn = childProcess.spawn;
  let owned;
  t.after(async () => {
    try {
      if (owned) {
        try {
          report({ event: 'teardown-result', result: await owned.stop() });
        } catch (error) {
          report({ event: 'teardown-error', error: errorReceipt(error) });
          const record = events.findLast((event) => event.event === 'owned-members');
          if (record)
            report({ event: 'recovery-result', result: await OwnedBrowserProcess.fromCustody(record).stop() });
          throw error;
        }
      }
    } finally {
      childProcess.execFileSync = originalExec;
      childProcess.spawn = originalSpawn;
      syncBuiltinESMExports();
      clearTimeout(deadline);
      await rm(directory, { recursive: true, force: true });
    }
  });
  childProcess.spawn = function (executable, args, options) {
    const child = originalSpawn.call(this, executable, args, options);
    report({
      event: 'fixture-launch',
      pid: child.pid,
      expectedPgid: options.detached ? child.pid : undefined,
      executable,
      args,
      actionCwd: process.cwd(),
      directory,
      fixtureLeaseMs: 10000,
      birthVerified: false,
    });
    return child;
  };
  childProcess.execFileSync = function (command, args, options) {
    try {
      const result = originalExec.call(this, command, args, options);
      report({ event: 'metadata-read', command, args, timeout: options.timeout, bytes: Buffer.byteLength(result) });
      return result;
    } catch (error) {
      report({ event: 'metadata-error', command, args, timeout: options.timeout, error: errorReceipt(error) });
      throw error;
    }
  };
  syncBuiltinESMExports();
  try {
    const command = nodeCommand([
      new URL('./fixtures/owned-browser-parent.mjs', import.meta.url).pathname,
      directory,
      'parent-exits',
    ]);
    owned = new OwnedBrowserProcess(command.executable, command.args, {
      terminateGraceMs: 100,
      killGraceMs: 1500,
      custodyPath: null,
      onCustody: (event) => {
        events.push(event);
        report({ event: 'custody', record: event });
      },
    });
    const readyDeadline = performance.now() + 3000;
    let identity;
    while (!identity) {
      try {
        identity = JSON.parse(await readFile(join(directory, 'ready'), 'utf8'));
      } catch (error) {
        if (error.code !== 'ENOENT') throw error;
        if (performance.now() >= readyDeadline) throw new Error('Synthetic process readiness deadline');
        await delay(10);
      }
    }
    report({ event: 'fixture-ready', identity });
    assert.ok(owned.capture().some((member) => member.pid === identity.child));
    const exited = once(owned.child, 'exit');
    await writeFile(join(directory, 'release-parent'), 'release', { flag: 'wx' });
    await exited;
    assert.equal(owned.child.exitCode, 0);
    const result = await owned.stop();
    assert.equal(result.groupAbsent, true);
    assert.equal(result.parentClosed, true);
    assert.deepEqual(await owned.stop(), result);
    report({ event: 'case-pass', result });
  } catch (error) {
    report({ event: 'case-error', error: errorReceipt(error), stack: error.stack });
    throw error;
  }
});
