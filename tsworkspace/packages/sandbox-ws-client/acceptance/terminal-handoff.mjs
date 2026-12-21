import { randomBytes } from 'node:crypto';
import { once } from 'node:events';

import WebSocket from 'ws';

function requireCheck(condition) {
  if (!condition) throw new Error('Acceptance condition failed');
}

async function identity(origin, cookie, expiry) {
  const response = await fetch(new URL('/auth/session', origin), {
    headers: { cookie },
    redirect: 'error',
    signal: AbortSignal.timeout(10000),
  });
  requireCheck(response.status === 200);
  const session = await response.json();
  for (const value of [session.issuer, session.subject, session.sessionTag]) {
    requireCheck(typeof value === 'string' && value.trim());
  }
  requireCheck(Number.isSafeInteger(session.expiresAtMs) && session.expiresAtMs > expiry + 15000);
  return session;
}

function device(socket, binding, cursor) {
  const { terminal_id } = binding;
  let serial = 0;
  let text = '';
  let exitedAt;
  let pending;
  let failed = false;
  function fail() {
    failed = true;
    pending?.reject(new Error('Invalid stream or disconnected device'));
  }
  socket.on('close', fail);
  socket.on('error', fail);
  socket.on('message', (bytes) => {
    try {
      const frame = JSON.parse(bytes.toString());
      if (frame.kind === 'response') {
        requireCheck(pending?.id === String(serial) && frame.id === pending.id);
        pending.resolve(frame);
        pending = undefined;
        return;
      }
      requireCheck(frame.kind === 'event' && frame.stream_id === terminal_id && !exitedAt);
      const event = frame.event;
      requireCheck(
        Number.isSafeInteger(event.seq) && event.seq >= 0 && (cursor === undefined || event.seq === cursor + 1),
      );
      cursor = event.seq;
      if (event.type === 'exit') exitedAt = Date.now();
      else {
        requireCheck(event.type === 'data' && typeof event.data === 'string');
        text = (text + Buffer.from(event.data, 'base64').toString()).slice(-65536);
      }
      if (pending?.ready?.()) pending.resolve();
    } catch {
      fail();
    }
  });

  async function wait(criteria, timeout = 10000) {
    requireCheck(!failed && !pending && timeout > 0);
    if (criteria.ready?.()) return;
    const { promise, resolve, reject } = Promise.withResolvers();
    pending = { ...criteria, resolve, reject };
    const timer = setTimeout(fail, timeout);
    try {
      return await promise;
    } finally {
      clearTimeout(timer);
      pending = undefined;
    }
  }

  async function call(action, payload, denial) {
    const id = String(++serial);
    socket.send(JSON.stringify({ kind: 'request', id, tool: 'sandbox_terminal_' + action, payload }));
    const { result, error } = await wait({ id });
    if (denial) requireCheck(result == null && error?.code === 'terminal_failed' && error.kind === denial);
    else if (action === 'attach') {
      requireCheck(
        error == null &&
          result?.outcome === 'opened' &&
          result.terminal_id === terminal_id &&
          result.persistent === true &&
          (result.read_only ?? false) === payload.read_only,
      );
    } else requireCheck(error == null && result?.outcome === 'done');
  }

  return {
    attach: (read_only, denial) => call('attach', { ...binding, read_only, resume_from: cursor }, denial),
    input: (line, denial) => call('input', { terminal_id, data: Buffer.from(line + '\n').toString('base64') }, denial),
    detach: () => call('detach', { terminal_id }),
    async match(pattern) {
      await wait({ ready: () => pattern.test(text) });
      return { pid: pattern.exec(text)[1], cursor };
    },
    async expiry(deadline) {
      await wait({ ready: () => Boolean(exitedAt) }, deadline + 15000 - Date.now());
      requireCheck(exitedAt >= deadline);
    },
  };
}

export async function check(env) {
  let stage = 'configuration';
  const sockets = [];
  try {
    const {
      HANDOFF_ORIGIN: origin,
      HANDOFF_COOKIE_A: a,
      HANDOFF_COOKIE_B: b,
      HANDOFF_LEASE_ID: lease_id,
      HANDOFF_TERMINAL_ID: terminal_id,
    } = env;
    const expiry = Number(env.HANDOFF_EXPIRES_AT_MS);
    const url = new URL(origin);
    requireCheck(
      origin === url.origin &&
        (url.protocol === 'https:' ||
          (url.protocol === 'http:' && ['localhost', '127.0.0.1', '[::1]'].includes(url.hostname))),
    );
    requireCheck(
      a &&
        b &&
        a !== b &&
        /^[A-Za-z0-9_-]{1,128}$/.test(lease_id ?? '') &&
        /^[A-Za-z0-9_-]{1,64}$/.test(terminal_id ?? '') &&
        Number.isSafeInteger(expiry) &&
        expiry > Date.now() &&
        expiry <= Date.now() + 1800000,
    );
    stage = 'distinct authenticated sessions';
    const sessions = await Promise.all([identity(origin, a, expiry), identity(origin, b, expiry)]);
    function verify([left, right]) {
      requireCheck(
        left.sessionTag !== right.sessionTag && left.issuer === right.issuer && left.subject === right.subject,
      );
    }
    verify(sessions);
    url.protocol = url.protocol === 'https:' ? 'wss:' : 'ws:';
    url.pathname = '/v1/ws';
    function connect(cookie) {
      const socket = new WebSocket(url, {
        origin,
        headers: cookie ? { cookie } : {},
        handshakeTimeout: 10000,
        followRedirects: false,
        maxPayload: 1048576,
      });
      sockets.push(socket);
      socket.on('error', () => {});
      return socket;
    }
    async function open(cookie, cursor) {
      const socket = connect(cookie);
      const client = device(socket, { lease_id, terminal_id }, cursor);
      await once(socket, 'open');
      return client;
    }
    stage = 'anonymous upgrade denial';
    const anonymous = connect();
    const response = await new Promise((resolve, reject) => {
      anonymous.once('open', () => reject(new Error('Anonymous upgrade')));
      anonymous.once('error', reject);
      anonymous.once('unexpected-response', (_, res) => resolve(res));
    });
    response.destroy();
    requireCheck([401, 403].includes(response.statusCode));

    stage = 'writer routing and exclusive control';
    const first = await open(a);
    await first.attach(false);
    const second = await open(b);
    await second.attach(false, 'id_in_use');
    stage = 'read-only enforcement';
    await second.attach(true);
    await second.input(':', 'not_found');
    const nonce = randomBytes(16).toString('hex');
    const marker = (phase) => new RegExp(phase + ':' + nonce + ':([1-9][0-9]*):end');
    const print = (phase) => `printf '${phase}:%s:%s:end\\n' "$handoff_nonce" "$$"`;
    await first.input(`handoff_nonce=${nonce}; ${print('before')}`);
    const before = await second.match(marker('before'));
    stage = 'detach and replay';
    await second.detach();
    await first.input(print('missed'));
    requireCheck((await first.match(marker('missed'))).pid === before.pid);
    await first.detach();
    await first.input(':', 'not_found');
    const resumed = await open(b, before.cursor);
    await resumed.attach(false);
    requireCheck((await resumed.match(marker('missed'))).pid === before.pid);
    stage = 'resumed shell identity';
    await first.attach(true);
    await resumed.input(print('after') + '; unset handoff_nonce');
    for (const reader of [resumed, first]) requireCheck((await reader.match(marker('after'))).pid === before.pid);
    stage = 'lease expiry';
    requireCheck(Date.now() < expiry);
    await first.expiry(expiry);
    stage = 'post-expiry sessions and denial on the original route';
    const current = await Promise.all([identity(origin, a, expiry), identity(origin, b, expiry)]);
    verify(current);
    requireCheck(current.every((s, i) => s.sessionTag === sessions[i].sessionTag && s.expiresAtMs > Date.now()));
    await second.attach(true, 'not_found');
  } catch {
    throw new Error('Terminal handoff failed during ' + stage);
  } finally {
    for (const socket of sockets) socket.terminate();
  }
}

if (import.meta.main) {
  try {
    await check(process.env);
    console.log('PASS authenticated terminal handoff, replay, shell continuity and expiry');
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
