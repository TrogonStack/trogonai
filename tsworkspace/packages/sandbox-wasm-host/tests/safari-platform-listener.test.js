import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import test from 'node:test';

import {
  safariDriverPath,
  safariHTTPServicePath,
  safariCodeIdentityArguments,
  verifySafariCodeIdentity,
  verifySafariPlatformListener,
  safariProcessIdentity,
} from './safari-platform-listener.js';
import { startSafariDriver } from './safari-webdriver.js';
const owners = [
  { pid: '4321', address: '127.0.0.1:7000' },
  { pid: '4321', address: '[::1]:7000' },
];
const request = { port: 7000, childPid: 2345, parentPid: 1234, uid: 501, owners };
function dependencies(overrides = {}) {
  const driver = { pid: 2345, ppid: 1234, uid: 501, startTime: 'today', executable: safariDriverPath };
  const service = { pid: 4321, ppid: 1, uid: 501, startTime: 'older-than-driver', executable: safariHTTPServicePath };
  return {
    resolvePath: async (p) => p,
    verifyCode: async () => true,
    inspectProcess: async (pid) => ({ ...(pid === 2345 ? driver : service) }),
    ...overrides,
  };
}
test('codesign uses literal requirement and explicit resource-envelope policy', async () => {
  const calls = [];
  assert.equal(
    await verifySafariCodeIdentity(safariHTTPServicePath, 'com.apple.WebDriver.HTTPService', true, async (c, args) => {
      calls.push([c, args]);
    }),
    true,
  );
  assert.deepEqual(calls, [
    [
      '/usr/bin/codesign',
      [
        '--verify',
        '--ignore-resources',
        '-R',
        '=anchor apple and identifier "com.apple.WebDriver.HTTPService"',
        safariHTTPServicePath,
      ],
    ],
  ]);
  assert.deepEqual(safariCodeIdentityArguments(safariDriverPath, 'com.apple.safaridriver'), [
    '--verify',
    '-R',
    '=anchor apple and identifier "com.apple.safaridriver"',
    safariDriverPath,
  ]);
});
test('signature rejection is never retried with weaker requirements', async () => {
  let calls = 0;
  assert.equal(
    await verifySafariCodeIdentity(safariHTTPServicePath, 'com.apple.WebDriver.HTTPService', true, async () => {
      calls++;
      throw new Error('suppressed');
    }),
    false,
  );
  assert.equal(calls, 1);
});
test('same UID stable Apple service may predate direct child', async () => {
  assert.equal(await verifySafariPlatformListener(request, dependencies()), true);
});
for (const [label, change] of [
  ['other UID', (m) => ({ ...m, uid: 502 })],
  ['other executable', (m) => ({ ...m, executable: '/tmp/other' })],
  ['wrong driver parent', (m) => ({ ...m, ppid: 999 })],
]) {
  test(label + ' refuses platform custody', async () => {
    const deps = dependencies();
    const original = deps.inspectProcess;
    deps.inspectProcess = async (pid) => change(await original(pid));
    assert.equal(await verifySafariPlatformListener(request, deps), false);
  });
}
test('unsigned expected path and wildcard listener remain refused', async () => {
  assert.equal(await verifySafariPlatformListener(request, dependencies({ verifyCode: async () => false })), false);
  assert.equal(
    await verifySafariPlatformListener({ ...request, owners: [{ pid: '4321', address: '*:7000' }] }, dependencies()),
    false,
  );
});
test('process identity change during signature validation is refused', async () => {
  let reads = 0;
  const deps = dependencies();
  const original = deps.inspectProcess;
  deps.inspectProcess = async (pid) => ({ ...(await original(pid)), startTime: ++reads > 2 ? 'changed' : 'first' });
  assert.equal(await verifySafariPlatformListener(request, deps), false);
});
function child() {
  const c = new EventEmitter();
  c.pid = 2345;
  c.signals = [];
  c.kill = (s) => {
    c.signals.push(s);
    queueMicrotask(() => {
      c.emit('exit', 0, s);
      c.emit('close', 0, s);
    });
    return true;
  };
  return c;
}
test('platform listener stop signals only direct child then requires endpoint absence', async () => {
  const c = child();
  let absent = 0;
  const owner = await startSafariDriver({
    platform: 'darwin',
    reservePort: async () => 7000,
    createChild: () => c,
    findListenerOwners: async () => owners,
    verifyPlatformListener: async () => true,
    waitPortAbsent: async (p) => {
      assert.equal(p, 7000);
      absent++;
      return true;
    },
  });
  await owner.stop();
  await owner.stop();
  assert.deepEqual(c.signals, ['SIGTERM']);
  assert.equal(absent, 1);
});
test('endpoint remaining after direct child close fails cleanup without service signals', async () => {
  const c = child();
  const owner = await startSafariDriver({
    platform: 'darwin',
    reservePort: async () => 7000,
    createChild: () => c,
    findListenerOwners: async () => owners,
    verifyPlatformListener: async () => true,
    waitPortAbsent: async () => false,
  });
  await assert.rejects(owner.stop(), /absence unconfirmed/);
  assert.deepEqual(c.signals, ['SIGTERM']);
});
test('child exit during verification prevents platform listener readiness', async () => {
  const c = child();
  await assert.rejects(
    startSafariDriver({
      platform: 'darwin',
      reservePort: async () => 7000,
      createChild: () => c,
      findListenerOwners: async () => owners,
      verifyPlatformListener: async () => {
        c.emit('exit', 0, null);
        c.emit('close', 0, null);
        return true;
      },
    }),
  );
  assert.deepEqual(c.signals, []);
});
test('chosen listener changing owner during verification is refused', async () => {
  const c = child();
  let reads = 0;
  await assert.rejects(
    startSafariDriver({
      platform: 'darwin',
      reservePort: async () => 7000,
      createChild: () => c,
      findListenerOwners: async () => (++reads === 1 ? owners : [{ pid: '5432', address: '127.0.0.1:7000' }]),
      verifyPlatformListener: async () => true,
    }),
  );
  assert.deepEqual(c.signals, ['SIGTERM']);
});

test('process start-time parsing uses a fixed C locale', async () => {
  let locale;
  const metadata = await safariProcessIdentity(
    2345,
    async (command, args, options) => {
      assert.equal(command, '/bin/ps');
      assert.equal(args.includes('comm='), true);
      locale = options.env.LC_ALL;
      return { stdout: '2345 1234 501 Mon Nov 30 11:43:02 2026 /System/example\n' };
    },
    async (p) => p,
  );
  assert.equal(locale, 'C');
  assert.equal(metadata.pid, 2345);
});
