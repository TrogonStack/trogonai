import assert from 'node:assert/strict';
import childProcess from 'node:child_process';
import { EventEmitter, once } from 'node:events';
import { copyFile, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { syncBuiltinESMExports } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';

import { OwnedBrowserProcess } from './owned-browser-process.js';

test('persistent leader loads from a source directory containing spaces', { timeout: 5000 }, async () => {
  const directory = await mkdtemp(join(tmpdir(), 'owned browser helper '));
  let owned;
  try {
    await writeFile(join(directory, 'package.json'), JSON.stringify({ type: 'module' }));
    for (const name of ['owned-browser-process.js', 'owned-browser-node-command.js', 'owned-browser-leader.mjs']) {
      await copyFile(new URL('./' + name, import.meta.url), join(directory, name));
    }
    const { OwnedBrowserProcess: CopiedProcess } = await import(
      pathToFileURL(join(directory, 'owned-browser-process.js')).href
    );
    owned = new CopiedProcess(process.execPath, ['-e', 'process.exit(7)'], { persistentGroupLeader: true });
    const result = await Promise.race([
      once(owned.child, 'browser-exit').then(([code, signal]) => ({ source: 'browser', code, signal })),
      once(owned.child, 'exit').then(([code, signal]) => ({ source: 'leader', code, signal })),
    ]);
    assert.deepEqual(result, { source: 'browser', code: 7, signal: null });
    assert.equal((await owned.stop()).groupAbsent, true);
  } finally {
    await owned?.stop();
    await rm(directory, { recursive: true, force: true });
  }
});

test(
  'persistent leader retains custody of a child born during browser shutdown',
  {
    skip: process.platform === 'win32',
    timeout: 10000,
  },
  async (t) => {
    const directory = await mkdtemp(join(tmpdir(), 'owned-browser-late-shutdown-'));
    const events = [];
    let lastMembersBeforeLeaderExit;
    let owned;
    owned = new OwnedBrowserProcess(
      process.execPath,
      [new URL('./fixtures/owned-browser-shutdown-child.mjs', import.meta.url).pathname, directory],
      {
        persistentGroupLeader: true,
        onCustody: (event) =>
          events.push({
            ...event,
            directChildLive: !!owned && owned.child.exitCode === null && owned.child.signalCode === null,
          }),
      },
    );
    owned.child.once('exit', () => {
      lastMembersBeforeLeaderExit = events.findLast((event) => event.event === 'owned-members');
    });
    t.after(async () => {
      try {
        await owned.stop();
      } catch {}
      const deadline = performance.now() + 2000;
      while (true) {
        try {
          process.kill(-owned.child.pid, 0);
        } catch (error) {
          if (error.code === 'ESRCH') break;
          throw error;
        }
        assert.ok(performance.now() < deadline, 'bounded synthetic group did not disappear');
        await delay(10);
      }
      await rm(directory, { recursive: true, force: true });
    });
    const deadline = performance.now() + 3000;
    while (true) {
      try {
        await readFile(directory + '/ready');
        break;
      } catch (error) {
        if (error.code !== 'ENOENT') throw error;
      }
      assert.ok(performance.now() < deadline, 'synthetic readiness deadline');
      await delay(10);
    }
    const leader = owned.capture().find((member) => member.pid === owned.child.pid);
    const result = await owned.stop();
    const late = Number(await readFile(directory + '/late', 'utf8'));
    assert.equal(result.groupAbsent, true);
    assert.equal(result.parentClosed, true);
    const registered = events.find(
      (event) => event.event === 'owned-members' && event.members.some((member) => member.pid === late),
    );
    assert.ok(registered);
    assert.equal(registered.directChildLive, true);
    const retainedLeader = registered.members.find((member) => member.pid === leader.pid);
    assert.ok(retainedLeader);
    for (const key of ['pid', 'group', 'start', 'executable', 'parentPid'])
      assert.equal(retainedLeader[key], leader[key]);
    assert.equal(leader.parentPid, process.pid);
    assert.deepEqual(
      lastMembersBeforeLeaderExit.members.map((member) => member.pid),
      [leader.pid],
    );
    assert.deepEqual(
      events.filter((event) => event.event === 'group-signal').map((event) => event.signal),
      ['SIGTERM'],
    );
    assert.equal(
      events.some((event) => event.event === 'sampling-error'),
      false,
    );
  },
);

test('persistent leader forwards the actual browser exit and keeps ignored output', { timeout: 5000 }, async () => {
  const owned = new OwnedBrowserProcess(
    process.execPath,
    ['-e', 'console.log("synthetic stdout"); console.error("synthetic stderr"); process.exit(7)'],
    {
      persistentGroupLeader: true,
    },
  );
  try {
    assert.equal(owned.child.stdout, null);
    assert.equal(owned.child.stderr, null);
    assert.deepEqual(await once(owned.child, 'browser-exit'), [7, null]);
    assert.equal(owned.child.exitCode, null);
    assert.equal((await owned.stop()).groupAbsent, true);
  } finally {
    await owned.stop();
  }
});

test(
  'persistent leader preserves browser debugging pipes and then releases the group',
  {
    skip: process.platform === 'win32',
    timeout: 10000,
  },
  async () => {
    const signals = [];
    const owned = new OwnedBrowserProcess(
      process.execPath,
      [
        '--input-type=module',
        '-e',
        "import { createReadStream, writeSync } from 'node:fs';" +
          "createReadStream(null, { fd: 3 }).once('data', (data) => writeSync(4, data));",
      ],
      {
        persistentGroupLeader: true,
        debuggingPipe: true,
        onCustody: (event) => {
          if (event.event === 'group-signal') signals.push(event.signal);
        },
      },
    );
    try {
      const [request, response] = owned.child.stdio.slice(3, 5);
      assert.ok(request?.writable && response?.readable, 'browser debugging pipes must be exposed');
      const reply = once(response, 'data', { signal: AbortSignal.timeout(3000) });
      request.write('debug-request\0');
      const [chunk] = await reply;
      assert.equal(chunk.toString(), 'debug-request\0');
      const result = await owned.stop();
      assert.equal(result.parentClosed, true);
      assert.equal(result.groupAbsent, true);
      assert.deepEqual(signals, ['SIGTERM']);
    } finally {
      await owned.stop();
    }
  },
);

test('persistent leader forwards browser spawn failure and cleans up its leader', { timeout: 5000 }, async () => {
  const owned = new OwnedBrowserProcess('/missing-persistent-browser-executable', [], { persistentGroupLeader: true });
  try {
    const [error] = await once(owned.child, 'error');
    assert.equal(error.code, 'ENOENT');
    assert.equal((await owned.stop()).groupAbsent, true);
  } finally {
    await owned.stop();
  }
});

test('persistent leader immediate cancellation is bounded and idempotent', { timeout: 10000 }, async () => {
  const owned = new OwnedBrowserProcess(process.execPath, ['-e', 'setTimeout(() => process.exit(0), 3000)'], {
    persistentGroupLeader: true,
  });
  const result = await owned.stop();
  assert.equal(result.groupAbsent, true);
  assert.equal(result.parentClosed, true);
  assert.deepEqual(await owned.stop(), result);
});

test('persistent leader retains bounded hard-kill escalation for a resistant browser', { timeout: 5000 }, async () => {
  const directory = await mkdtemp(join(tmpdir(), 'owned-browser-resistant-'));
  const events = [];
  const owned = new OwnedBrowserProcess(
    process.execPath,
    [
      '--input-type=module',
      '-e',
      'import fs from "node:fs"; process.on("SIGTERM", () => {}); fs.writeFileSync(process.argv[1], "ready"); setTimeout(() => process.exit(0), 3000)',
      directory + '/ready',
    ],
    {
      persistentGroupLeader: true,
      terminateGraceMs: 100,
      killGraceMs: 1500,
      onCustody: (event) => events.push(event),
    },
  );
  try {
    const deadline = performance.now() + 2000;
    while (true) {
      try {
        await readFile(directory + '/ready');
        break;
      } catch (error) {
        if (error.code !== 'ENOENT') throw error;
      }
      assert.ok(performance.now() < deadline);
      await delay(10);
    }
    owned.capture();
    assert.equal((await owned.stop()).groupAbsent, true);
    assert.deepEqual(
      events.filter((event) => event.event === 'group-signal').map((event) => event.signal),
      ['SIGTERM', 'SIGKILL'],
    );
  } finally {
    await owned.stop();
    await rm(directory, { recursive: true, force: true });
  }
});

test('persistent leader option preserves Windows direct-child fallback', { timeout: 5000 }, async () => {
  const owned = new OwnedBrowserProcess(process.execPath, ['-e', 'setTimeout(() => process.exit(0), 3000)'], {
    persistentGroupLeader: true,
    platform: 'win32',
  });
  const result = await owned.stop();
  assert.equal(result.scope, 'direct-child-only');
  assert.equal(result.groupAbsent, null);
  assert.equal(result.parentClosed, true);
  assert.equal(owned.child.connected, false);
});

for (const variant of ['dead-helper', 'changed-helper-birth']) {
  test('persistent leader refuses group signals after ' + variant, async () => {
    const group = 1900001;
    const leader = {
      pid: group,
      parentPid: process.pid,
      group,
      state: 'S',
      start: 'Mon Nov 30 11:22:24 2026',
      executable: '/synthetic/leader',
    };
    let rows = [leader];
    const child = new EventEmitter();
    Object.assign(child, { pid: group, exitCode: null, signalCode: null, connected: true });
    const originals = { spawn: childProcess.spawn, exec: childProcess.execFileSync, kill: process.kill };
    let signals = 0;
    let owned;
    childProcess.spawn = () => child;
    childProcess.execFileSync = () =>
      rows
        .map((member) =>
          [member.pid, member.parentPid, member.group, member.state, member.start, member.executable].join(' '),
        )
        .join('\n');
    process.kill = (_pid, signal) => {
      if (signal !== 0) signals++;
    };
    syncBuiltinESMExports();
    try {
      owned = new OwnedBrowserProcess('/synthetic/browser', [], { persistentGroupLeader: true, platform: 'darwin' });
      rows = [{ ...leader, pid: group + 1, parentPid: 1, executable: '/synthetic/late-child' }];
      if (variant === 'dead-helper') child.exitCode = 9;
      else rows.unshift({ ...leader, start: 'Mon Nov 30 11:22:25 2026' });
      assert.throws(
        () => owned.capture(),
        (error) => error.kind === 'unverified-group-identity',
      );
      await assert.rejects(owned.stop(), (error) => error.kind === 'unverified-group-identity');
      assert.equal(signals, 0);
    } finally {
      if (owned) await owned.stop().catch(() => {});
      childProcess.spawn = originals.spawn;
      childProcess.execFileSync = originals.exec;
      process.kill = originals.kill;
      syncBuiltinESMExports();
    }
  });
}
