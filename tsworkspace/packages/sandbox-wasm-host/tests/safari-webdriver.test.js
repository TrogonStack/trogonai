import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { createServer } from 'node:http';
import test from 'node:test';

import { SafariWebDriver, startSafariDriver } from './safari-webdriver.js';

async function fixture(t, mode) {
  const requests = [];
  let stopped = 0;
  const server = createServer(async (req, res) => {
    let body = '';
    for await (const part of req) body += part;
    requests.push([req.method, req.url, body ? JSON.parse(body) : undefined]);
    if (mode === 'delayed-session' && req.url === '/session') await new Promise((resolve) => setTimeout(resolve, 30));
    const fail =
      (mode === 'navigation-failure' && req.url.endsWith('/url')) ||
      (mode === 'session-failure' && req.url === '/session');
    const session = {
      sessionId: 'owned-fixture',
      capabilities: { browserName: mode === 'wrong-browser' ? 'WebKit' : 'Safari' },
    };
    if (mode === 'delete-hang' && req.method === 'DELETE') return;
    res.writeHead(fail ? 500 : 200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ value: fail ? { error: 'unknown error' } : req.url === '/session' ? session : null }));
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => {
    server.closeAllConnections();
    server.close();
  });
  const owner = {
    endpoint: 'http://127.0.0.1:' + server.address().port,
    closed: new Promise(() => {}),
    async stop() {
      stopped++;
    },
  };
  const browser = new SafariWebDriver({ driverFactory: async () => owner, commandTimeoutMs: 100 });
  return {
    browser,
    requests,
    get stopped() {
      return stopped;
    },
  };
}

test('Safari session requests macOS Safari and deletes its own session before stopping driver', async (t) => {
  const f = await fixture(t);
  await f.browser.open('http://127.0.0.1:1234/?gpu');
  await f.browser.stop();
  await f.browser.stop();
  assert.deepEqual(
    f.requests.map(([m, p]) => [m, p]),
    [
      ['POST', '/session'],
      ['POST', '/session/owned-fixture/url'],
      ['DELETE', '/session/owned-fixture'],
    ],
  );
  assert.deepEqual(f.requests[0][2], {
    capabilities: { alwaysMatch: { browserName: 'Safari', platformName: 'mac', pageLoadStrategy: 'none' } },
  });
  assert.equal(f.stopped, 1);
});
for (const mode of ['navigation-failure', 'wrong-browser'])
  test(mode + ' deletes created session and stops only owned driver', async (t) => {
    const f = await fixture(t, mode);
    await assert.rejects(f.browser.open('http://127.0.0.1:1234/'));
    assert.ok(f.requests.some(([m, p]) => m === 'DELETE' && p === '/session/owned-fixture'));
    assert.equal(f.stopped, 1);
  });
test('DELETE timeout still stops owned driver and reports cleanup failure', async (t) => {
  const f = await fixture(t, 'delete-hang');
  await f.browser.open('http://127.0.0.1:1234/');
  await assert.rejects(f.browser.stop());
  assert.equal(f.stopped, 1);
});

test('session creation failure stops driver without inventing a session to delete', async (t) => {
  const f = await fixture(t, 'session-failure');
  await assert.rejects(f.browser.open('http://127.0.0.1:1234/'));
  assert.equal(f.stopped, 1);
  assert.equal(f.requests.length, 1);
});
test('cleanup concurrent with session creation deletes eventual owned session', async (t) => {
  const f = await fixture(t, 'delayed-session');
  const opened = f.browser.open('http://127.0.0.1:1234/');
  const rejected = assert.rejects(opened);
  while (!f.requests.length) await new Promise((resolve) => setTimeout(resolve, 1));
  await f.browser.stop();
  await rejected;
  assert.ok(f.requests.some(([m]) => m === 'DELETE'));
  assert.ok(!f.requests.some(([, p]) => p.endsWith('/url')));
  assert.equal(f.stopped, 1);
});

test('cleanup awaits pending factory and closes eventual driver exactly once without creating a session', async () => {
  const factory = Promise.withResolvers();
  let stopped = 0;
  let cleanupFinished = false;
  const browser = new SafariWebDriver({ driverFactory: () => factory.promise });
  const opened = assert.rejects(browser.open('http://127.0.0.1:1234/'), /cancelled/);
  const cleanup = browser.stop().then(() => {
    cleanupFinished = true;
  });
  try {
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(cleanupFinished, false);
  } finally {
    factory.resolve({
      get endpoint() {
        assert.fail('Cancelled startup must not issue a session command');
      },
      async stop() {
        stopped++;
      },
    });
    await Promise.all([opened, cleanup, browser.stop()]);
  }
  assert.equal(stopped, 1);
});

test('cleanup settles when pending factory rejects without owning a driver', async () => {
  const factory = Promise.withResolvers();
  const failure = new Error('Factory failed');
  const browser = new SafariWebDriver({ driverFactory: () => factory.promise });
  const opened = assert.rejects(browser.open('http://127.0.0.1:1234/'), failure);
  const cleanup = browser.stop();
  factory.reject(failure);
  await Promise.all([opened, cleanup, browser.stop()]);
});

test('pending factory cannot be opened a second time', async () => {
  const factory = Promise.withResolvers();
  let calls = 0;
  const browser = new SafariWebDriver({
    driverFactory: () => {
      calls++;
      return factory.promise;
    },
  });
  const opened = assert.rejects(browser.open('http://127.0.0.1:1234/'));
  const second = assert.rejects(browser.open('http://127.0.0.1:1234/'), /already used/);
  const cleanup = browser.stop();
  factory.reject(new Error('Factory failed'));
  await Promise.all([opened, second, cleanup]);
  assert.equal(calls, 1);
});

function driverChild() {
  const child = new EventEmitter();
  child.pid = 12345;
  child.signals = [];
  child.kill = (signal) => {
    child.signals.push(signal);
    queueMicrotask(() => child.emit('close', 0, signal));
    return true;
  };
  return child;
}
test('driver listener custody rejects a foreign listener and signals only its child', async () => {
  const child = driverChild();
  await assert.rejects(
    startSafariDriver({
      platform: 'darwin',
      reservePort: async () => 1234,
      createChild: () => child,
      verifyPlatformListener: async () => false,
      findListenerOwners: async () => [{ pid: '54321', address: '127.0.0.1:1234' }],
    }),
    /Unowned/,
  );
  assert.deepEqual(child.signals, ['SIGTERM']);
});
test('owned driver cleanup is idempotent and awaits child close', async () => {
  const child = driverChild();
  const owner = await startSafariDriver({
    platform: 'darwin',
    reservePort: async () => 1234,
    createChild: () => child,
    findListenerOwners: async () => [{ pid: '12345', address: '127.0.0.1:1234' }],
  });
  assert.equal(owner.endpoint, 'http://127.0.0.1:1234');
  await owner.stop();
  await owner.stop();
  await owner.closed;
  assert.deepEqual(child.signals, ['SIGTERM']);
});

test('non-loopback listener refuses even when its PID matches the driver', async () => {
  const child = driverChild();
  await assert.rejects(
    startSafariDriver({
      platform: 'darwin',
      reservePort: async () => 1234,
      createChild: () => child,
      findListenerOwners: async () => [{ pid: '12345', address: '*:1234' }],
    }),
    /Unowned/,
  );
  assert.deepEqual(child.signals, ['SIGTERM']);
});
test('driver exit before cleanup prevents any further signal', async () => {
  const child = driverChild();
  const owner = await startSafariDriver({
    platform: 'darwin',
    reservePort: async () => 1234,
    createChild: () => child,
    findListenerOwners: async () => [{ pid: '12345', address: '127.0.0.1:1234' }],
  });
  child.emit('exit', 0, null);
  child.emit('close', 0, null);
  await owner.stop();
  assert.deepEqual(child.signals, []);
});

test('kill error from a live driver cannot confirm child close or successful cleanup', async () => {
  const child = driverChild();
  child.kill = (signal) => {
    child.signals.push(signal);
    child.emit('error', new Error('Failed to deliver signal'));
    return false;
  };
  const owner = await startSafariDriver({
    platform: 'darwin',
    reservePort: async () => 1234,
    createChild: () => child,
    findListenerOwners: async () => [{ pid: '12345', address: '127.0.0.1:1234' }],
  });
  let closed = false;
  owner.closed.then(() => {
    closed = true;
  });
  await assert.rejects(owner.stop(), /did not close/);
  assert.equal(closed, false);
  assert.deepEqual(child.signals, ['SIGTERM', 'SIGKILL']);
});

test('exit without close is not reaped and prevents further signals', async () => {
  const child = driverChild();
  const owner = await startSafariDriver({
    platform: 'darwin',
    reservePort: async () => 1234,
    createChild: () => child,
    findListenerOwners: async () => [{ pid: '12345', address: '127.0.0.1:1234' }],
  });
  child.emit('exit', 0, null);
  await assert.rejects(owner.stop(), /close unconfirmed/);
  assert.deepEqual(child.signals, []);
});

test('spawn failure awaits close without attempting to signal a nonexistent process', async () => {
  const child = driverChild();
  child.pid = undefined;
  const failure = new Error('Spawn failed');
  await assert.rejects(
    startSafariDriver({
      platform: 'darwin',
      reservePort: async () => 1234,
      createChild: () => {
        queueMicrotask(() => {
          child.emit('error', failure);
          child.emit('close', -1, null);
        });
        return child;
      },
      findListenerOwners: async () => [],
    }),
    failure,
  );
  assert.deepEqual(child.signals, []);
});

import {
  parseSafariDriverListeners,
  findSafariDriverListeners,
  SafariDriverDiscoveryError,
} from './safari-webdriver.js';
test('lsof descriptor-delimited listener fields parse without weakening ownership data', () => {
  assert.deepEqual(parseSafariDriverListeners('p2345\nf9\nn127.0.0.1:7000\nf10\nn[::1]:7000\np6789\nf0\nn*:7000\n'), [
    { pid: '2345', address: '127.0.0.1:7000' },
    { pid: '2345', address: '[::1]:7000' },
    { pid: '6789', address: '*:7000' },
  ]);
});
for (const fixture of [
  'f9\np2345\nn127.0.0.1:7000\n',
  'p2345\nn127.0.0.1:7000\n',
  'p2345\nftext\nn127.0.0.1:7000\n',
  'p2345\nf9u\nn127.0.0.1:7000\n',
  'p2345\nf9\nf10\nn127.0.0.1:7000\n',
  'p2345\nf9\n',
  'p2345\nf9\nn127.0.0.1:7000\ncprivate\n',
]) {
  test('malformed lsof descriptor syntax or placement is refused ' + JSON.stringify(fixture).length, () => {
    assert.throws(
      () => parseSafariDriverListeners(fixture),
      (e) => e instanceof SafariDriverDiscoveryError && e.diagnostic.stage === 'lsof-metadata',
    );
  });
}
test('lsof command failures expose only typed safe categories', async () => {
  for (const [failure, expected] of [
    [{ code: 'ENOENT' }, { stage: 'lsof-spawn', category: 'spawn-failed', exitCode: null }],
    [
      { code: 'ERR_CHILD_PROCESS_STDIO_MAXBUFFER', killed: true },
      { stage: 'lsof-command', category: 'output-limit', exitCode: null },
    ],
    [{ code: 1 }, { stage: 'lsof-command', category: 'nonzero-exit', exitCode: 1 }],
    [
      { killed: true, signal: 'SIGTERM' },
      { stage: 'lsof-command', category: 'timeout', exitCode: null },
    ],
  ]) {
    await assert.rejects(
      findSafariDriverListeners(7000, async () => {
        throw Object.assign(new Error('private detail'), failure);
      }),
      (e) => e instanceof SafariDriverDiscoveryError && assert.deepEqual(e.diagnostic, expected) === undefined,
    );
  }
});
test('readiness reports driver early exit separately from discovery errors', async () => {
  const child = driverChild();
  const diagnostics = [];
  await assert.rejects(
    startSafariDriver({
      platform: 'darwin',
      reservePort: async () => 7000,
      createChild: () => child,
      findListenerOwners: async () => {
        child.emit('exit', 0, null);
        child.emit('close', 0, null);
        return [];
      },
      onDiagnostic: (e) => diagnostics.push(e),
    }),
  );
  assert.ok(diagnostics.some((e) => e.stage === 'driver-readiness' && e.category === 'early-exit'));
});

import { SafariWebDriverProtocolError } from './safari-webdriver.js';
for (const code of ['session not created', 'invalid session id', 'unexpected private wire value']) {
  test('session refusal retains only a known W3C code ' + code.length, async (t) => {
    const diagnostics = [];
    const server = createServer((_req, res) => {
      res.writeHead(500, { 'Content-Type': 'application/json' });
      res.end(
        JSON.stringify({
          value: { error: code, message: 'private-remote-detail', sessionId: 'private-remote-session' },
        }),
      );
    });
    await new Promise((r) => server.listen(0, '127.0.0.1', r));
    t.after(() => {
      server.closeAllConnections();
      server.close();
    });
    let stopped = 0;
    const browser = new SafariWebDriver({
      driverFactory: async () => ({
        endpoint: 'http://127.0.0.1:' + server.address().port,
        stop: async () => {
          stopped++;
        },
      }),
      onDiagnostic: (d) => diagnostics.push(d),
    });
    const safeCode = code === 'unexpected private wire value' ? 'unrecognized-protocol-error' : code;
    await assert.rejects(browser.open('http://127.0.0.1:1234'), (e) => {
      assert.ok(e instanceof SafariWebDriverProtocolError);
      assert.deepEqual(e.diagnostic, {
        operation: 'session-create',
        category: 'protocol',
        code: safeCode,
        httpStatus: 500,
      });
      assert.doesNotMatch(JSON.stringify(e), /private-remote|unexpected private/);
      assert.doesNotMatch(e.message, /private-remote|unexpected private/);
      return true;
    });
    assert.equal(stopped, 1);
    assert.deepEqual(diagnostics, [
      { operation: 'session-create', outcome: 'failed', category: 'protocol', code: safeCode, httpStatus: 500 },
    ]);
  });
}
test('successful protocol diagnostics report DELETE completion without session identifiers', async (t) => {
  const diagnostics = [];
  const server = createServer((req, res) => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(
      JSON.stringify({
        value:
          req.url === '/session'
            ? { sessionId: 'private-remote-session', capabilities: { browserName: 'Safari' } }
            : null,
      }),
    );
  });
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  t.after(() => {
    server.closeAllConnections();
    server.close();
  });
  const browser = new SafariWebDriver({
    driverFactory: async () => ({ endpoint: 'http://127.0.0.1:' + server.address().port, stop: async () => {} }),
    onDiagnostic: (d) => diagnostics.push(d),
  });
  await browser.open('http://127.0.0.1:1234');
  await browser.stop();
  assert.deepEqual(diagnostics, [
    { operation: 'session-create', outcome: 'completed' },
    { operation: 'navigate', outcome: 'completed' },
    { operation: 'session-delete', outcome: 'completed' },
  ]);
});
