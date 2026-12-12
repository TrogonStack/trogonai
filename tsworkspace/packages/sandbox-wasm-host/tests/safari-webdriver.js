import { spawn, execFile } from 'node:child_process';
import { createServer } from 'node:net';
import { setTimeout as delay } from 'node:timers/promises';
import { promisify } from 'node:util';

import { verifySafariPlatformListener, waitForSafariPortAbsent } from './safari-platform-listener.js';

const execute = promisify(execFile);

async function unusedPort() {
  const server = createServer();
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  const port = server.address().port;
  await new Promise((resolve, reject) => server.close((error) => (error ? reject(error) : resolve())));
  return port;
}

async function waitWithin(promise, milliseconds) {
  let timer;
  try {
    await Promise.race([
      promise,
      new Promise((resolve) => {
        timer = setTimeout(resolve, milliseconds);
      }),
    ]);
  } finally {
    clearTimeout(timer);
  }
}

class SafariDriverOwnershipError extends Error {}

export class SafariDriverDiscoveryError extends Error {
  constructor(stage, category, exitCode = null) {
    super('Safari listener discovery failed');
    this.diagnostic = Object.freeze({ stage, category, exitCode });
  }
}

export function parseSafariDriverListeners(stdout) {
  const malformed = () => {
    throw new SafariDriverDiscoveryError('lsof-metadata', 'invalid-fields');
  };
  if (typeof stdout !== 'string' || stdout.length > 4096) malformed();
  if (!stdout.length) return [];
  const owners = [];
  let pid,
    descriptorPending = false,
    processHasName = false;
  const lines = stdout.split('\n');
  if (lines.at(-1) === '') lines.pop();
  for (const line of lines) {
    if (/^p[1-9][0-9]*$/.test(line) && Number.isSafeInteger(Number(line.slice(1)))) {
      if (descriptorPending || (pid && !processHasName)) malformed();
      pid = line.slice(1);
      processHasName = false;
    } else if (/^f(?:0|[1-9][0-9]*)$/.test(line) && Number.isSafeInteger(Number(line.slice(1)))) {
      if (!pid || descriptorPending) malformed();
      descriptorPending = true;
    } else if (line.startsWith('n') && line.length > 1) {
      if (!pid || !descriptorPending) malformed();
      owners.push({ pid, address: line.slice(1) });
      descriptorPending = false;
      processHasName = true;
    } else malformed();
  }
  if (descriptorPending || (pid && !processHasName)) malformed();
  return owners;
}

export async function findSafariDriverListeners(port, executeListenerCommand = execute) {
  let stdout;
  try {
    ({ stdout } = await executeListenerCommand(
      '/usr/sbin/lsof',
      ['-nP', '-a', '-iTCP:' + port, '-sTCP:LISTEN', '-Fpn'],
      { timeout: 500, maxBuffer: 4096 },
    ));
  } catch (error) {
    if (error.code === 'ERR_CHILD_PROCESS_STDIO_MAXBUFFER')
      throw new SafariDriverDiscoveryError('lsof-command', 'output-limit');
    if (error.killed) throw new SafariDriverDiscoveryError('lsof-command', 'timeout');
    if (Number.isInteger(error.code)) throw new SafariDriverDiscoveryError('lsof-command', 'nonzero-exit', error.code);
    throw new SafariDriverDiscoveryError('lsof-spawn', 'spawn-failed');
  }
  return parseSafariDriverListeners(stdout);
}

export async function startSafariDriver({
  platform = process.platform,
  reservePort = unusedPort,
  createChild = (port) => spawn('/usr/bin/safaridriver', ['--port', String(port)], { stdio: 'ignore' }),
  findListenerOwners = findSafariDriverListeners,
  onDiagnostic = () => {},
  verifyPlatformListener = verifySafariPlatformListener,
  waitPortAbsent = waitForSafariPortAbsent,
} = {}) {
  if (platform !== 'darwin') throw new Error('Safari WebDriver requires macOS');
  const diagnostic = (value) => {
    try {
      onDiagnostic(value);
    } catch {}
  };
  const port = await reservePort();
  const child = createChild(port);
  let exit;
  let failure;
  let reaped = false;
  const closed = new Promise((resolve) => {
    child.on('error', (error) => {
      failure = error;
    });
    child.once('exit', () => {
      exit ??= new Error('Safari driver exited');
    });
    child.once('close', () => {
      exit ??= new Error('Safari driver exited');
      reaped = true;
      resolve();
    });
  });
  let stopping;
  let platformOwned = false;
  const owner = {
    endpoint: 'http://127.0.0.1:' + port,
    closed,
    stop() {
      return (stopping ??= (async () => {
        if (exit || child.pid === undefined) {
          await waitWithin(closed, 1000);
          if (!reaped) throw new Error('Owned Safari driver close unconfirmed');
        } else {
          child.kill('SIGTERM');
          await waitWithin(closed, 2000);
          if (!exit) {
            child.kill('SIGKILL');
            await waitWithin(closed, 1000);
          }
          if (!reaped) throw new Error('Owned Safari driver did not close');
        }
        if (platformOwned && !(await waitPortAbsent(port))) {
          diagnostic({ stage: 'listener-cleanup', category: 'endpoint-remains-or-unavailable' });
          throw new Error('Safari listener endpoint absence unconfirmed');
        }
      })());
    },
  };
  try {
    const deadline = Date.now() + 5000;
    while (Date.now() < deadline) {
      if (failure || exit) {
        diagnostic({ stage: 'driver-readiness', category: failure ? 'spawn-failed' : 'early-exit' });
        throw failure ?? exit;
      }
      try {
        const owners = await findListenerOwners(port);
        if (failure || exit) {
          diagnostic({ stage: 'driver-readiness', category: failure ? 'spawn-failed' : 'early-exit' });
          throw failure ?? exit;
        }
        if (!owners.length || owners.some(({ address }) => !['127.0.0.1:' + port, '[::1]:' + port].includes(address)))
          throw new SafariDriverOwnershipError('Unowned Safari driver listener');
        if (owners.some(({ pid }) => pid !== String(child.pid))) {
          if (!(await verifyPlatformListener({ port, childPid: child.pid, owners })))
            throw new SafariDriverOwnershipError('Unowned Safari driver listener');
          const checkedOwners = await findListenerOwners(port);
          const listenerSet = (rows) => JSON.stringify(rows.map(({ pid, address }) => [pid, address]).sort());
          if (failure || exit || listenerSet(owners) !== listenerSet(checkedOwners))
            throw new SafariDriverOwnershipError('Safari listener changed during verification');
          platformOwned = true;
          diagnostic({ stage: 'listener-custody', category: 'verified-platform-service' });
        } else diagnostic({ stage: 'listener-custody', category: 'direct-child' });
        return owner;
      } catch (error) {
        diagnostic(
          error instanceof SafariDriverDiscoveryError
            ? error.diagnostic
            : {
                stage: 'listener-discovery',
                category: error instanceof SafariDriverOwnershipError ? 'ownership-refused' : 'unexpected-error',
              },
        );
        if (error instanceof SafariDriverOwnershipError) throw error;
      }
      await delay(50);
    }
    diagnostic({ stage: 'driver-readiness', category: 'timeout' });
    throw new Error('Safari driver startup timed out');
  } catch (error) {
    await owner.stop();
    throw error;
  }
}

const webDriverErrorCodes = new Set([
  'element click intercepted',
  'element not interactable',
  'insecure certificate',
  'invalid argument',
  'invalid cookie domain',
  'invalid element state',
  'invalid selector',
  'invalid session id',
  'javascript error',
  'move target out of bounds',
  'no such alert',
  'no such cookie',
  'no such element',
  'no such frame',
  'no such shadow root',
  'no such window',
  'script timeout',
  'session not created',
  'stale element reference',
  'timeout',
  'unable to capture screen',
  'unable to set cookie',
  'unexpected alert open',
  'unknown command',
  'unknown error',
  'unknown method',
  'unsupported operation',
  'detached shadow root',
]);

export class SafariWebDriverProtocolError extends Error {
  constructor(operation, category, code, httpStatus = null) {
    const safeCode =
      category === 'protocol' && webDriverErrorCodes.has(code)
        ? code
        : category === 'protocol'
          ? 'unrecognized-protocol-error'
          : category;
    super('Safari WebDriver ' + safeCode);
    this.diagnostic = Object.freeze({ operation, category, code: safeCode, httpStatus });
  }
}

export class SafariWebDriver {
  #factory;
  #timeout;
  #owner;
  #starting;
  #session;
  #stopping;
  #pending;
  #onDiagnostic;
  constructor({ driverFactory = startSafariDriver, commandTimeoutMs = 5000, onDiagnostic = () => {} } = {}) {
    if (!(commandTimeoutMs > 0 && commandTimeoutMs <= 10000)) throw new Error('Invalid Safari command bound');
    this.#factory = driverFactory;
    this.#timeout = commandTimeoutMs;
    this.#onDiagnostic = onDiagnostic;
  }
  get closed() {
    return this.#owner.closed;
  }
  #command(operation, method, path, body) {
    const notify = (value) => {
      try {
        this.#onDiagnostic(value);
      } catch {}
    };
    const command = this.#request(operation, method, path, body).then(
      (value) => {
        notify({ operation, outcome: 'completed' });
        return value;
      },
      (error) => {
        notify({
          operation,
          outcome: 'failed',
          ...(error instanceof SafariWebDriverProtocolError ? error.diagnostic : { category: 'client-error' }),
        });
        throw error;
      },
    );
    this.#pending = command;
    return command.finally(() => {
      if (this.#pending === command) this.#pending = undefined;
    });
  }
  async #request(operation, method, path, body) {
    let response;
    try {
      response = await fetch(this.#owner.endpoint + path, {
        method,
        headers: { 'Content-Type': 'application/json' },
        ...(body === undefined ? {} : { body: JSON.stringify(body) }),
        signal: AbortSignal.timeout(this.#timeout),
      });
    } catch {
      throw new SafariWebDriverProtocolError(operation, 'transport-failed');
    }
    let result;
    try {
      result = await response.json();
    } catch {
      throw new SafariWebDriverProtocolError(operation, 'invalid-json-response', undefined, response.status);
    }
    if (!result || typeof result !== 'object' || !('value' in result))
      throw new SafariWebDriverProtocolError(operation, 'invalid-response-shape', undefined, response.status);
    if (!response.ok || result?.value?.error)
      throw new SafariWebDriverProtocolError(operation, 'protocol', result?.value?.error, response.status);
    if (
      method === 'POST' &&
      path === '/session' &&
      typeof result.value?.sessionId === 'string' &&
      result.value.sessionId.length
    )
      this.#session = result.value.sessionId;
    return result.value;
  }
  async open(url) {
    if (this.#starting || this.#stopping) throw new Error('Safari session already used');
    this.#starting = Promise.resolve()
      .then(() => this.#factory())
      .then((owner) => {
        this.#owner = owner;
      });
    await this.#starting;
    if (this.#stopping) {
      await this.stop();
      throw new Error('Safari startup cancelled');
    }
    try {
      const session = await this.#command('session-create', 'POST', '/session', {
        capabilities: { alwaysMatch: { browserName: 'Safari', platformName: 'mac', pageLoadStrategy: 'none' } },
      });
      if (!this.#session || session.capabilities?.browserName?.toLowerCase() !== 'safari')
        throw new Error('Expected an actual Safari WebDriver session');
      if (this.#stopping) throw new Error('Safari startup cancelled');
      await this.#command('navigate', 'POST', '/session/' + encodeURIComponent(this.#session) + '/url', { url });
    } catch (error) {
      await this.stop();
      throw error;
    }
  }
  stop() {
    return (this.#stopping ??= (async () => {
      await this.#starting?.catch(() => {});
      if (!this.#owner) return;
      try {
        await this.#pending?.catch(() => {});
        if (this.#session)
          await this.#command('session-delete', 'DELETE', '/session/' + encodeURIComponent(this.#session));
      } finally {
        await this.#owner.stop();
      }
    })());
  }
}
