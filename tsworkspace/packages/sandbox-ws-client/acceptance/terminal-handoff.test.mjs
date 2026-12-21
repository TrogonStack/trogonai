import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { createServer } from 'node:http';
import { test } from 'node:test';

import { WebSocketServer } from 'ws';

import { check } from './terminal-handoff.mjs';

async function fixture(t, fault) {
  const expiry = Date.now() + 1200;
  const shell = spawn('/bin/sh', [], { env: {}, stdio: ['pipe', 'pipe', 'ignore'] });
  const history = [];
  const terminal_id = 'fixture';
  const hub = new WebSocketServer({ noServer: true });
  const server = createServer((req, res) => {
    assert.equal(req.url, '/auth/session');
    res.end(
      JSON.stringify({
        issuer: 'fixture',
        subject: 'owner',
        sessionTag: fault === 'same' ? 'shared' : req.headers.cookie,
        expiresAtMs: expiry + 60000,
      }),
    );
  });
  let writer;
  let ended = false;
  const send = (socket, frame) => socket.send(JSON.stringify(frame));
  function emit(event) {
    const frame = { kind: 'event', stream_id: terminal_id, event: { ...event, seq: history.length } };
    history.push(frame);
    for (const socket of hub.clients) if (socket.attached) send(socket, frame);
  }
  shell.stdout.on('data', (data) => {
    for (const chunk of [data.subarray(0, 8), data.subarray(8)]) emit({ type: 'data', data: chunk.toString('base64') });
  });
  shell.once('exit', () => {
    ended = true;
    emit({ type: 'exit' });
  });
  const timer = setTimeout(() => shell.kill(), expiry + 50 - Date.now());
  t.after(() => {
    clearTimeout(timer);
    shell.kill();
    for (const socket of hub.clients) socket.terminate();
    hub.close();
    server.closeAllConnections();
    server.close();
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const origin = 'http://127.0.0.1:' + server.address().port;
  server.on('upgrade', (req, stream, head) => {
    assert.equal(req.url, '/v1/ws');
    assert.equal(req.headers.origin, origin);
    if (!req.headers.cookie && fault !== 'anonymous') {
      stream.end('HTTP/1.1 401 Unauthorized\r\nConnection: close\r\n\r\n');
      return;
    }
    hub.handleUpgrade(req, stream, head, (socket) => {
      socket.on('message', (bytes) => {
        const { id, tool, payload } = JSON.parse(bytes.toString());
        assert.equal(payload.terminal_id, terminal_id);
        const reply = (result) => send(socket, { kind: 'response', id, result });
        const deny = (kind) => send(socket, { kind: 'response', id, error: { code: 'terminal_failed', kind } });
        if (tool === 'sandbox_terminal_attach') {
          assert.equal(payload.lease_id, 'lease');
          if (ended && fault !== 'stale') return deny('not_found');
          if (writer && !payload.read_only) return deny('id_in_use');
          if (payload.resume_from !== undefined && !payload.read_only) {
            assert.equal(req.headers.cookie, 'device=b');
            if (fault === 'route') return deny('not_found');
          }
          if (!payload.read_only) writer = socket;
          socket.attached = true;
          reply({ outcome: 'opened', terminal_id, persistent: true, read_only: payload.read_only });
          for (const frame of history) if (frame.event.seq > (payload.resume_from ?? -1)) send(socket, frame);
        } else if (tool === 'sandbox_terminal_detach') {
          if (writer === socket) writer = undefined;
          socket.attached = false;
          reply({ outcome: 'done' });
        } else {
          assert.equal(tool, 'sandbox_terminal_input');
          if (socket !== writer && fault !== 'writable') return deny('not_found');
          const input = Buffer.from(payload.data, 'base64').toString();
          shell.stdin.write(fault === 'changed' && input.includes('after') ? input.replace('$$', '9999999999') : input);
          reply({ outcome: 'done' });
        }
      });
    });
  });
  return {
    HANDOFF_ORIGIN: origin,
    HANDOFF_COOKIE_A: 'device=a',
    HANDOFF_COOKIE_B: 'device=b',
    HANDOFF_LEASE_ID: 'lease',
    HANDOFF_TERMINAL_ID: terminal_id,
    HANDOFF_EXPIRES_AT_MS: String(expiry),
  };
}

test('two sessions share a real shell across detach, replay and expiry', async (t) => {
  await check(await fixture(t));
});

for (const [fault, stage] of Object.entries({
  same: 'distinct authenticated sessions',
  anonymous: 'anonymous upgrade denial',
  writable: 'read-only enforcement',
  changed: 'resumed shell identity',
  route: 'detach and replay',
  stale: 'post-expiry sessions and denial on the original route',
})) {
  test('rejects ' + fault, async (t) => {
    await assert.rejects(check(await fixture(t, fault)), { message: 'Terminal handoff failed during ' + stage });
  });
}
