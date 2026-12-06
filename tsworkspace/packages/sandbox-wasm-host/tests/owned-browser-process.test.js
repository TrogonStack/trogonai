import assert from 'node:assert/strict';
import childProcess, { spawn } from 'node:child_process';
import { EventEmitter, once } from 'node:events';
import { mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises';
import { syncBuiltinESMExports } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';

import { nodeCommand } from './owned-browser-node-command.js';
import { OwnedBrowserProcess } from './owned-browser-process.js';

async function fixture(
  t,
  mode,
  { expectedStopFailure = false, terminateGraceMs = 100, killGraceMs = 1500, custodyRecordLimit } = {},
) {
  const directory = await mkdtemp(join(tmpdir(), 'owned-browser-test-'));
  const events = [];
  const command = nodeCommand([
    new URL('./fixtures/owned-browser-parent.mjs', import.meta.url).pathname,
    directory,
    mode,
  ]);
  const owned = new OwnedBrowserProcess(command.executable, command.args, {
    terminateGraceMs,
    killGraceMs,
    custodyRecordLimit,
    onCustody: (event) => events.push(event),
  });
  t.after(async () => {
    try {
      try {
        await owned.stop();
      } catch (error) {
        const record = events.findLast((event) => event.event === 'owned-members');
        if (record) await OwnedBrowserProcess.fromCustody(record).stop();
        if (!expectedStopFailure) throw error;
      }
    } finally {
      await rm(directory, { recursive: true, force: true });
    }
  });
  const deadline = performance.now() + 3000;
  let identity;
  while (!identity) {
    try {
      identity = JSON.parse(await readFile(directory + '/ready', 'utf8'));
    } catch (error) {
      if (error.code !== 'ENOENT') throw error;
      if (performance.now() > deadline) throw new Error('Synthetic process readiness deadline');
      await delay(10);
    }
  }
  assert.ok(owned.capture().some((member) => member.pid === identity.child));
  return { directory, events, identity, owned };
}

const posix = { skip: process.platform === 'win32', timeout: 10000 };

test('owned browser cleanup removes descendants after the direct parent exits', posix, async (t) => {
  const { directory, owned } = await fixture(t, 'parent-exits');
  const exited = once(owned.child, 'exit');
  await writeFile(directory + '/release-parent', 'release', { flag: 'wx' });
  await exited;
  assert.equal(owned.child.exitCode, 0);
  const result = await owned.stop();
  assert.equal(result.groupAbsent, true);
  assert.equal(result.parentClosed, true);
  assert.deepEqual(await owned.stop(), result);
});

test('owned browser cleanup terminates a live parent and its descendants', posix, async (t) => {
  const { owned } = await fixture(t, 'running');
  const result = await owned.stop();
  assert.equal(result.groupAbsent, true);
  assert.equal(owned.child.signalCode, 'SIGTERM');
});

for (const { sample, liveness, reject = false } of [
  { sample: 'empty', liveness: 'present' },
  { sample: 'empty', liveness: 'EPERM' },
  { sample: 'known-zombie', liveness: 'present' },
  { sample: 'known-zombie', liveness: 'EPERM' },
  { sample: 'known-mutable', liveness: 'present' },
  { sample: 'unknown-zombie', liveness: 'present', reject: true },
  { sample: 'reused-birth', liveness: 'present', reject: true },
  { sample: 'mixed-live', liveness: 'present', reject: true },
]) {
  test(sample + ' observation with ' + liveness + ' liveness preserves custody', posix, async (t) => {
    const { owned, events } = await fixture(t, 'running', { expectedStopFailure: reject });
    const known = events.findLast((event) => event.event === 'owned-members').members;
    const originalExec = childProcess.execFileSync;
    const originalKill = process.kill;
    let afterTerm = false;
    let probes = 0;
    let emptyReads = 0;
    childProcess.execFileSync = function (command, ...args) {
      if (command === '/bin/ps' && afterTerm && emptyReads === 0) {
        emptyReads++;
        if (sample === 'empty') return '';
        const rows = known.map((member) => ({ ...member, state: 'Z', executable: '(synthetic-zombie)' }));
        if (sample === 'known-mutable')
          rows.forEach((member, index) => {
            member.state = index === 0 ? 'Us' : '?E';
          });
        if (sample === 'unknown-zombie')
          rows.forEach((member) => {
            member.pid += 1000000;
          });
        if (sample === 'reused-birth')
          rows.forEach((member) => {
            member.start = 'Mon Jan 1 00:00:00 1970';
          });
        if (sample === 'mixed-live') rows.push({ ...rows[0], pid: rows[0].pid + 1000000, state: 'S' });
        return rows
          .map(
            (member) =>
              `${member.pid} ${member.parentPid} ${member.group} ${member.state} ${member.start} ${member.executable}`,
          )
          .join('\n');
      }
      return originalExec.call(this, command, ...args);
    };
    syncBuiltinESMExports();
    process.kill = function (pid, signal) {
      if (pid === -owned.child.pid && signal === 'SIGTERM') afterTerm = true;
      if (pid === -owned.child.pid && signal === 0 && afterTerm && probes < 3) {
        probes++;
        if (liveness === 'EPERM') {
          const error = new Error('Unconfirmed synthetic liveness');
          error.code = 'EPERM';
          throw error;
        }
        return true;
      }
      return originalKill.call(this, pid, signal);
    };
    try {
      if (reject) {
        await assert.rejects(owned.stop(), (error) => error.kind === 'unverified-group-identity');
        assert.ok(events.some((event) => event.event === 'sampling-error'));
      } else {
        assert.equal((await owned.stop()).groupAbsent, true);
        assert.ok(events.some((event) => event.event === 'group-members-unconfirmed'));
        assert.ok(!events.some((event) => event.event === 'sampling-error'));
        assert.ok(
          !events.some(
            (event) =>
              event.event === 'owned-members' &&
              event.members.some((member) => member.executable === '(synthetic-zombie)'),
          ),
        );
      }
      assert.equal(emptyReads, 1);
      assert.equal(probes, 3);
    } finally {
      childProcess.execFileSync = originalExec;
      syncBuiltinESMExports();
      process.kill = originalKill;
    }
  });
}

for (const sample of ['empty', 'known-zombie', 'known-mutable'])
  test('recorded ' + sample + ' membership cannot authorize a group signal', posix, async (t) => {
    const { events: ownerEvents } = await fixture(t, 'running', { expectedStopFailure: true });
    const record = ownerEvents.findLast((event) => event.event === 'owned-members');
    const known = record.members;
    const events = [];
    const owned = OwnedBrowserProcess.fromCustody(record, { onCustody: (event) => events.push(event) });
    const originalExec = childProcess.execFileSync;
    childProcess.execFileSync = function (command, ...args) {
      if (command !== '/bin/ps') return originalExec.call(this, command, ...args);
      return sample === 'empty'
        ? ''
        : known
            .map(
              (member) =>
                `${member.pid} ${member.parentPid} ${member.group} ${sample === 'known-mutable' ? '?E' : 'Z'} ${member.start} (synthetic-zombie)`,
            )
            .join('\n');
    };
    syncBuiltinESMExports();
    try {
      assert.throws(
        () => owned.capture(),
        (error) => error.kind === 'unverified-group-identity',
      );
      await assert.rejects(owned.stop(), (error) => error.kind === 'unverified-group-identity');
      assert.ok(!events.some((event) => event.event === 'group-signal'));
    } finally {
      childProcess.execFileSync = originalExec;
      syncBuiltinESMExports();
    }
  });

test('owned browser cleanup escalates when the group ignores SIGTERM', posix, async (t) => {
  const { owned, events } = await fixture(t, 'ignore-term');
  const result = await owned.stop();
  assert.equal(result.groupAbsent, true);
  assert.ok(events.some((event) => event.event === 'group-signal' && event.signal === 'SIGKILL'));
  assert.equal(owned.child.signalCode, 'SIGKILL');
});

test(
  'recorded custody with persistent mutable executable uncertainty cannot authorize escalation',
  posix,
  async (t) => {
    const { owned, events: ownerEvents } = await fixture(t, 'running', { expectedStopFailure: true });
    const record = ownerEvents.findLast((event) => event.event === 'owned-members');
    const known = record.members;
    const events = [];
    const recorded = OwnedBrowserProcess.fromCustody(record, {
      terminateGraceMs: 350,
      onCustody: (event) => events.push(event),
    });
    const originalExec = childProcess.execFileSync;
    const originalKill = process.kill;
    let afterTerm = false;
    childProcess.execFileSync = function (command, ...args) {
      if (command !== '/bin/ps' || !afterTerm) return originalExec.call(this, command, ...args);
      return known
        .map((member) => `${member.pid} ${member.parentPid} ${member.group} Us ${member.start} (synthetic-transition)`)
        .join('\n');
    };
    syncBuiltinESMExports();
    process.kill = function (pid, signal) {
      if (pid === -owned.child.pid && signal === 'SIGTERM') {
        afterTerm = true;
        return true;
      }
      return originalKill.call(this, pid, signal);
    };
    const start = performance.now();
    try {
      await assert.rejects(recorded.stop(), (error) => error.kind === 'unverified-group-identity');
      assert.ok(!events.some((event) => event.event === 'group-signal' && event.signal === 'SIGKILL'));
      assert.ok(!events.some((event) => event.event === 'group-absent'));
      assert.ok(
        !events.some(
          (event) =>
            event.event === 'owned-members' &&
            event.members.some((member) => member.executable === '(synthetic-transition)'),
        ),
      );
      assert.ok(performance.now() - start < 2000);
    } finally {
      childProcess.execFileSync = originalExec;
      syncBuiltinESMExports();
      process.kill = originalKill;
    }
  },
);

test('the retained nine-row Us/Z/?E observation preserves anchors until ESRCH', posix, async (t) => {
  const directory = await mkdtemp(join(tmpdir(), 'owned-browser-nine-'));
  const events = [];
  const command = nodeCommand([new URL('./fixtures/owned-browser-many.mjs', import.meta.url).pathname, directory]);
  const owned = new OwnedBrowserProcess(command.executable, command.args, {
    terminateGraceMs: 100,
    killGraceMs: 1500,
    onCustody: (event) => events.push(event),
  });
  t.after(async () => {
    try {
      try {
        await owned.stop();
      } catch (error) {
        await OwnedBrowserProcess.fromCustody(events.findLast((event) => event.event === 'owned-members')).stop();
        throw error;
      }
    } finally {
      await rm(directory, { recursive: true, force: true });
    }
  });
  let identity;
  const deadline = performance.now() + 5000;
  while (!identity) {
    try {
      identity = JSON.parse(await readFile(directory + '/ready.json', 'utf8'));
    } catch (error) {
      if (error.code !== 'ENOENT') throw error;
      if (performance.now() > deadline) throw new Error('Nine-row fixture readiness deadline');
      await delay(10);
    }
  }
  const captured = owned.capture();
  const ordered = [identity.owner, ...identity.children].map((pid) => captured.find((member) => member.pid === pid));
  assert.equal(ordered.length, 10);
  assert.ok(ordered.every(Boolean));
  const states = ['Us', 'Z', 'Z', 'Z', '?E', '?E', '?E', 'Z', 'Z'];
  const rows = [0, 1, 2, 3, 4, 6, 7, 8, 9].map((index, i) => ({
    ...ordered[index],
    state: states[i],
    executable: '(synthetic-transition)',
  }));
  const originalExec = childProcess.execFileSync;
  const originalKill = process.kill;
  let afterTerm = false;
  let samples = 0;
  let probes = 0;
  childProcess.execFileSync = function (command, ...args) {
    if (command === '/bin/ps' && afterTerm && samples === 0) {
      samples++;
      return rows
        .map(
          (member) =>
            `${member.pid} ${member.parentPid} ${member.group} ${member.state} ${member.start} ${member.executable}`,
        )
        .join('\n');
    }
    return originalExec.call(this, command, ...args);
  };
  syncBuiltinESMExports();
  process.kill = function (pid, signal) {
    if (pid === -owned.child.pid && signal === 'SIGTERM') afterTerm = true;
    if (pid === -owned.child.pid && signal === 0 && afterTerm && probes < 3) {
      probes++;
      return true;
    }
    return originalKill.call(this, pid, signal);
  };
  try {
    assert.equal((await owned.stop()).groupAbsent, true);
    assert.equal(samples, 1);
    assert.equal(probes, 3);
    const deferred = events.find((event) => event.event === 'group-members-unconfirmed');
    assert.equal(deferred.kind, 'known-birth-membership');
    assert.deepEqual(
      deferred.observation.knownBirths.map((member) => member.state),
      states,
    );
    assert.ok(
      !events.some(
        (event) =>
          event.event === 'owned-members' &&
          event.members.some((member) => member.executable === '(synthetic-transition)'),
      ),
    );
    assert.ok(!events.some((event) => event.event === 'group-signal' && event.signal === 'SIGKILL'));
  } finally {
    childProcess.execFileSync = originalExec;
    syncBuiltinESMExports();
    process.kill = originalKill;
  }
});

test('recorded ownership rejects a changed process identity without signaling', posix, async (t) => {
  const { events } = await fixture(t, 'running');
  const record = events.findLast((event) => event.event === 'owned-members');
  const attempted = [];
  const restored = OwnedBrowserProcess.fromCustody(
    {
      ...record,
      members: record.members.map((member) => ({ ...member, executable: member.executable + '.reused' })),
    },
    { onCustody: (event) => attempted.push(event) },
  );
  await assert.rejects(restored.stop(), (error) => error.kind === 'unverified-group-identity');
  assert.ok(!attempted.some((event) => event.event === 'group-signal'));
});

test('cleanup deadline fails explicitly and retained custody still permits external teardown', posix, async (t) => {
  const { owned, events } = await fixture(t, 'running', {
    expectedStopFailure: true,
    terminateGraceMs: 20,
    killGraceMs: 20,
  });
  const group = owned.child.pid;
  const original = process.kill;
  const fakeKernel = t.mock.method(process, 'kill', (pid, signal) => {
    if (pid === -group) return true;
    return original(pid, signal);
  });
  try {
    await assert.rejects(owned.stop(), (error) => error.kind === 'teardown-deadline');
  } finally {
    fakeKernel.mock.restore();
    const record = events.findLast((event) => event.event === 'owned-members');
    assert.equal((await OwnedBrowserProcess.fromCustody(record).stop()).groupAbsent, true);
  }
});

test('an external controller recovers exact recorded groups after the owning worker crashes', posix, async (t) => {
  const directory = await mkdtemp(join(tmpdir(), 'owned-browser-crash-'));
  const custodyPath = directory + '/custody.jsonl';
  const lastRecord = async () =>
    (await readFile(custodyPath, 'utf8'))
      .trim()
      .split('\n')
      .map((line) => JSON.parse(line))
      .findLast((event) => event.event === 'owned-members');
  t.after(async () => {
    try {
      const record = await lastRecord();
      if (record) await OwnedBrowserProcess.fromCustody(record).stop();
    } finally {
      await rm(directory, { recursive: true, force: true });
    }
  });
  const command = nodeCommand([
    new URL('./fixtures/owned-browser-owner.mjs', import.meta.url).pathname,
    directory,
    custodyPath,
  ]);
  const worker = spawn(command.executable, command.args, { stdio: 'ignore' });
  const deadline = setTimeout(() => worker.kill('SIGKILL'), 3000);
  const [code] = await once(worker, 'close');
  clearTimeout(deadline);
  assert.equal(code, 19);
  const record = await lastRecord();
  assert.ok(record.members.some((member) => member.pid !== record.ownerPid));
  const result = await OwnedBrowserProcess.fromCustody(record).stop();
  assert.equal(result.groupAbsent, true);
  assert.equal(result.parentClosed, null);
});

test('custody log exhaustion stays bounded and fails after cleaning the owned group', posix, async (t) => {
  const { owned, events } = await fixture(t, 'running', { expectedStopFailure: true, custodyRecordLimit: 3 });
  for (let i = 0; i < 4; i++) owned.capture();
  await assert.rejects(owned.stop(), (error) => error.kind === 'custody-log-bound');
  assert.ok(events.length <= 4);
  const record = events.findLast((event) => event.event === 'owned-members');
  assert.equal((await OwnedBrowserProcess.fromCustody(record).stop()).groupAbsent, true);
});

test('a nearly full custody file cannot grow beyond its byte bound', posix, async (t) => {
  const directory = await mkdtemp(join(tmpdir(), 'owned-browser-log-'));
  const custodyPath = directory + '/custody.jsonl';
  await writeFile(custodyPath, Buffer.alloc((4 << 20) - 1, 120));
  const command = nodeCommand(['-e', 'setTimeout(() => process.exit(3), 10000); setInterval(() => {}, 1000)']);
  const owned = new OwnedBrowserProcess(command.executable, command.args, { custodyPath });
  let record;
  t.after(async () => {
    try {
      try {
        await owned.stop();
      } catch (error) {
        if (!record) throw error;
        await OwnedBrowserProcess.fromCustody(record).stop();
      }
    } finally {
      await rm(directory, { recursive: true, force: true });
    }
  });
  record = { ownerPid: owned.child.pid, group: owned.child.pid, scope: owned.scope, members: owned.capture() };
  await assert.rejects(owned.stop(), (error) => error.kind === 'custody-log-bound');
  assert.equal((await stat(custodyPath)).size, (4 << 20) - 1);
});

test('exhausting custody on the final cleanup record cannot return success', { timeout: 3000 }, async () => {
  const events = [];
  const owned = new OwnedBrowserProcess('/missing-owned-browser-final-record', [], {
    custodyRecordLimit: 1,
    onCustody: (event) => events.push(event),
  });
  await once(owned.child, 'error');
  await assert.rejects(owned.stop(), (error) => error.kind === 'custody-log-bound');
  assert.deepEqual(
    events.map((event) => event.event),
    ['spawn-error', 'custody-log-bound'],
  );
});

test('a browser spawn failure has no group to signal and still closes', { timeout: 3000 }, async () => {
  const events = [];
  const owned = new OwnedBrowserProcess('/missing-owned-browser-executable', [], {
    terminateGraceMs: 100,
    killGraceMs: 100,
    onCustody: (event) => events.push(event),
  });
  const [error] = await once(owned.child, 'error');
  assert.equal(error.code, 'ENOENT');
  assert.equal((await owned.stop()).parentClosed, true);
  assert.ok(!events.some((event) => event.event === 'group-signal'));
});

test(
  'Windows fallback retains direct-child cleanup without claiming descendant custody',
  { timeout: 3000 },
  async () => {
    const command = nodeCommand(['-e', 'setInterval(() => {}, 1000)']);
    const owned = new OwnedBrowserProcess(command.executable, command.args, {
      platform: 'win32',
      terminateGraceMs: 100,
      killGraceMs: 1000,
    });
    const result = await owned.stop();
    assert.equal(result.scope, 'direct-child-only');
    assert.equal(result.groupAbsent, null);
    assert.equal(result.parentClosed, true);
  },
);

for (const variant of ['live', 'changed-leader-birth', 'exited', 'signaled', 'closed']) {
  test('direct child anchor: ' + variant, async () => {
    const group = 2000001;
    const leader = {
      pid: group,
      parentPid: 2000000,
      group,
      state: 'S',
      start: 'Mon Nov 30 11:22:24 2026',
      executable: '/fixture/direct',
    };
    let rows = [leader];
    let absent = false;
    const signals = [];
    const events = [];
    const child = new EventEmitter();
    Object.assign(child, { pid: group, exitCode: null, signalCode: null });
    const originals = { spawn: childProcess.spawn, exec: childProcess.execFileSync, kill: process.kill };
    childProcess.spawn = () => child;
    childProcess.execFileSync = (command, args, options) => {
      assert.equal(command, '/bin/ps');
      assert.equal(options.timeout, 500);
      return rows
        .map(
          (member) =>
            `${member.pid} ${member.parentPid} ${member.group} ${member.state} ${member.start} ${member.executable}`,
        )
        .join('\n');
    };
    process.kill = (pid, signal) => {
      assert.equal(pid, -group);
      signals.push(signal);
      assert.equal(signal, 0);
      const error = new Error('fixture liveness');
      error.code = absent ? 'ESRCH' : 'EPERM';
      throw error;
    };
    syncBuiltinESMExports();
    let owned;
    try {
      owned = new OwnedBrowserProcess('/fixture/direct', [], {
        platform: 'darwin',
        onCustody: (event) => events.push(event),
      });
      rows = [
        {
          ...leader,
          state: '?Es',
          executable: '(transition)',
          ...(variant === 'changed-leader-birth' ? { start: 'Mon Nov 30 11:22:25 2026' } : {}),
        },
        { ...leader, pid: group + 1, parentPid: group, state: 'S', executable: '/fixture/late-child' },
      ];
      if (variant === 'exited') child.exitCode = 0;
      if (variant === 'signaled') child.signalCode = 'SIGTERM';
      if (variant === 'closed') child.emit('close', 0);
      if (variant === 'live') {
        assert.deepEqual(owned.capture(), rows);
        const record = events.findLast((event) => event.event === 'owned-members');
        assert.deepEqual(record.observation, {
          memberCount: 2,
          knownBirths: [{ pid: group, start: leader.start, state: '?Es', executableChanged: true }],
          unknownBirths: [{ pid: group + 1, parentPid: group, start: leader.start, state: 'S', knownPid: false }],
          directChildLive: true,
          leaderKnownBirth: true,
        });
      } else {
        assert.throws(
          () => owned.capture(),
          (error) => error.kind === 'unverified-group-identity',
        );
      }
      assert.ok(signals.every((signal) => signal === 0));
    } finally {
      absent = true;
      child.emit('close', 0);
      await owned?.stop().catch(() => {});
      childProcess.spawn = originals.spawn;
      childProcess.execFileSync = originals.exec;
      process.kill = originals.kill;
      syncBuiltinESMExports();
    }
  });
}

for (const variant of ['unknown-live', 'unknown-zombie', 'reused-pid']) {
  test(variant + ' is refused without signals and retains the unrecognized birth diagnostic', () => {
    const group = 2000001;
    const known = Array.from({ length: 6 }, (_, index) => ({
      pid: group + index,
      parentPid: index ? group : 2000000,
      group,
      state: 'S',
      start: 'Mon Nov 30 11:22:24 2026',
      executable: '/fixture/known',
    }));
    const unknown = {
      ...known[1],
      pid: variant === 'reused-pid' ? known[1].pid : group + 99,
      parentPid: group,
      state: variant === 'unknown-zombie' ? 'Z' : 'S',
      start: 'Mon Nov 30 11:22:25 2026',
      executable: '/fixture/unrecognized',
    };
    const observed = [
      ...known.map((member, index) => ({ ...member, state: index ? 'Z' : '?Es', executable: '(fixture-transition)' })),
      unknown,
    ];
    const events = [];
    const owned = OwnedBrowserProcess.fromCustody(
      { ownerPid: group, group, scope: 'owned-process-group', members: known },
      { platform: 'darwin', onCustody: (event) => events.push(event) },
    );
    const originalExec = childProcess.execFileSync;
    const originalKill = process.kill;
    const signals = [];
    childProcess.execFileSync = (command, args, options) => {
      assert.equal(command, '/bin/ps');
      assert.deepEqual(args.slice(0, 2), ['-g', String(group)]);
      assert.equal(options.timeout, 500);
      return observed
        .map(
          (member) =>
            `${member.pid} ${member.parentPid} ${member.group} ${member.state} ${member.start} ${member.executable}`,
        )
        .join('\n');
    };
    syncBuiltinESMExports();
    process.kill = (pid, signal) => {
      assert.equal(pid, -group);
      signals.push(signal);
      assert.equal(signal, 0, 'Unrecognized members must never authorize a signal');
      const error = new Error('Unconfirmed fixture liveness');
      error.code = 'EPERM';
      throw error;
    };
    try {
      let failure;
      assert.throws(
        () => owned.capture(),
        (error) => {
          failure = error;
          return error.kind === 'unverified-group-identity';
        },
      );
      assert.deepEqual(signals, [0]);
      assert.equal(failure.observation.directChildLive, false);
      assert.equal(failure.observation.leaderKnownBirth, true);
      assert.equal(failure.observation.memberCount, 7);
      assert.equal(failure.observation.knownBirths.length, 6);
      assert.deepEqual(failure.observation.unknownBirths, [
        {
          pid: unknown.pid,
          parentPid: unknown.parentPid,
          start: unknown.start,
          state: unknown.state,
          knownPid: variant === 'reused-pid',
        },
      ]);
    } finally {
      childProcess.execFileSync = originalExec;
      syncBuiltinESMExports();
      process.kill = originalKill;
    }
  });
}

for (const variant of ['live-escalation', 'exit-before-escalation', 'close-before-escalation']) {
  test('direct child teardown authority: ' + variant, async () => {
    const group = 2000001;
    const leader = {
      pid: group,
      parentPid: 2000000,
      group,
      state: 'S',
      start: 'Mon Nov 30 11:22:24 2026',
      executable: '/fixture/direct',
    };
    let rows = [leader];
    let absent = false;
    const signals = [];
    const events = [];
    const child = new EventEmitter();
    Object.assign(child, { pid: group, exitCode: null, signalCode: null });
    const originals = { spawn: childProcess.spawn, exec: childProcess.execFileSync, kill: process.kill };
    childProcess.spawn = () => child;
    childProcess.execFileSync = (command, args, options) => {
      assert.equal(command, '/bin/ps');
      assert.equal(options.timeout, 500);
      return rows
        .map(
          (member) =>
            `${member.pid} ${member.parentPid} ${member.group} ${member.state} ${member.start} ${member.executable}`,
        )
        .join('\n');
    };
    process.kill = (pid, signal) => {
      assert.equal(pid, -group);
      if (signal === 0) {
        const error = new Error('fixture liveness');
        error.code = absent ? 'ESRCH' : 'EPERM';
        throw error;
      }
      signals.push(signal);
      if (signal === 'SIGTERM') {
        rows = [
          { ...leader, state: '?Es', executable: '(transition)' },
          { ...leader, pid: group + 1, parentPid: group, executable: '/fixture/late-child' },
        ];
        if (variant === 'exit-before-escalation') {
          child.exitCode = 0;
          child.emit('exit', 0);
        }
        if (variant === 'close-before-escalation') child.emit('close', 0);
      } else {
        assert.equal(signal, 'SIGKILL');
        assert.equal(variant, 'live-escalation', 'Exited child cannot authorize escalation');
        absent = true;
        child.signalCode = 'SIGKILL';
        child.emit('exit', null, 'SIGKILL');
        child.emit('close', null, 'SIGKILL');
      }
      return true;
    };
    syncBuiltinESMExports();
    let owned;
    try {
      owned = new OwnedBrowserProcess('/fixture/direct', [], {
        platform: 'darwin',
        terminateGraceMs: 5,
        killGraceMs: 5,
        onCustody: (event) => events.push(event),
      });
      if (variant === 'live-escalation') {
        const result = await owned.stop();
        assert.equal(result.groupAbsent, true);
        assert.equal(result.parentClosed, true);
        assert.deepEqual(signals, ['SIGTERM', 'SIGKILL']);
        const anchor = events.findLast((event) => event.event === 'owned-members' && event.observation);
        assert.equal(anchor.observation.directChildLive, true);
        assert.equal(anchor.observation.leaderKnownBirth, true);
        assert.equal(anchor.observation.unknownBirths[0].pid, group + 1);
      } else {
        await assert.rejects(owned.stop(), (error) => error.kind === 'unverified-group-identity');
        assert.deepEqual(signals, ['SIGTERM']);
        assert.ok(!events.some((event) => event.event === 'group-signal' && event.signal === 'SIGKILL'));
      }
    } finally {
      absent = true;
      child.emit('close', 0);
      await owned?.stop().catch(() => {});
      childProcess.spawn = originals.spawn;
      childProcess.execFileSync = originals.exec;
      process.kill = originals.kill;
      syncBuiltinESMExports();
    }
  });
}
