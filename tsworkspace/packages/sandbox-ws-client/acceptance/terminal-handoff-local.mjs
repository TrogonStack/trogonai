import { spawn } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { once } from 'node:events';
import { readFileSync, writeFileSync, mkdtempSync, rmSync } from 'node:fs';
import { createServer, request } from 'node:http';
import { tmpdir } from 'node:os';
import { resolve } from 'node:path';

import { SandboxWsClient, Sandbox, tenantId } from '../dist/index.js';
import { check } from './terminal-handoff.mjs';

const bin = resolve(import.meta.dirname, '../../../../rsworkspace/target/debug'),
  local = '127.0.0.1';
async function port() {
  const server = createServer();
  server.listen(0, local);
  await once(server, 'listening');
  const p = server.address().port;
  server.close();
  return p;
}
// Only the lease process is a placeholder. The worker starts a real interactive PTY.
const scratch = mkdtempSync(tmpdir() + '/handoff-'),
  agent = scratch + '/agent';
writeFileSync(agent, '#!/bin/sh\nexec /bin/sleep 180\n', { mode: 0o700 });
const nats = await port(),
  gateway = await port();
const http = 'http://' + local + ':' + gateway;
const dev = spawn(
  bin + '/trogon-sandbox-dev',
  [
    '--worker',
    'subprocess',
    '--api-key-file',
    resolve(scratch, 'dev-key'),
    '--agent-binary',
    agent,
    '--nats-port',
    String(nats),
    '--gateway-listen',
    local + ':' + gateway,
  ],
  {
    env: {
      SANDBOX_METRICS_ADDR: local + ':0',
      PATH: process.env.PATH,
      HOME: process.env.HOME,
      TMPDIR: tmpdir(),
      SANDBOX_EGRESS_PROXY_BINARY: bin + '/trogon-sandbox-egress-proxyd',
    },
    stdio: ['ignore', 'pipe', 'pipe'],
  },
);
let replica,
  other,
  apiKey,
  client,
  sandbox,
  stage = 'startup',
  origin;
dev.stderr.resume();
// Loopback fixture for the Board session and origin checks. Only this edge sees the upstream token.
const sessions = new Map(
  ['one', 'two'].map((tag) => [
    'session=' + randomBytes(32).toString('hex'),
    { issuer: 'local', subject: 'tester', sessionTag: tag, expiresAtMs: Date.now() + 300000 },
  ]),
);
const [a, b] = sessions.keys();
const edge = createServer((req, res) => {
  const s = sessions.get(req.headers.cookie);
  if (req.url !== '/auth/session' || !s || s.expiresAtMs <= Date.now()) return res.writeHead(401).end();
  res.writeHead(200, { 'content-type': 'application/json', 'cache-control': 'no-store' }).end(JSON.stringify(s));
});
const active = new Set();
edge.on('upgrade', async (req, socket, head) => {
  socket.on('error', () => socket.destroy());
  const s = sessions.get(req.headers.cookie);
  if (req.url !== '/v1/ws' || req.headers.origin !== origin || !s || s.expiresAtMs <= Date.now())
    return socket.end('HTTP/1.1 403 Forbidden\r\nConnection: close\r\nContent-Length: 0\r\n\r\n');
  try {
    const session = await fetch(http + '/v1/sessions', {
      method: 'POST',
      redirect: 'error',
      headers: { 'X-Sandbox-API-Key': apiKey },
      signal: AbortSignal.timeout(5000),
    });
    if (!session.ok) throw Error();
    const { token, expires_at } = await session.json();
    const upstream = request(http + '/v1/ws', {
      headers: {
        Connection: 'Upgrade',
        Upgrade: 'websocket',
        'sec-websocket-key': req.headers['sec-websocket-key'],
        'sec-websocket-version': '13',
        Authorization: 'Bearer ' + token,
      },
    });
    upstream.on('error', () => socket.destroy());
    upstream.on('response', (r) => {
      r.resume();
      socket.destroy();
    });
    upstream.on('upgrade', (r, remote, rest) => {
      remote.on('error', () => socket.destroy());
      active.add(socket);
      const timer = setTimeout(() => socket.destroy(), Math.min(expires_at * 1000, s.expiresAtMs) - Date.now());
      socket.on('close', () => {
        clearTimeout(timer);
        active.delete(socket);
        remote.destroy();
      });
      remote.on('close', () => socket.destroy());
      socket.write(
        'HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ' +
          r.headers['sec-websocket-accept'] +
          '\r\n\r\n',
      );
      if (rest.length) socket.write(rest);
      if (head.length) remote.write(head);
      socket.pipe(remote).pipe(socket);
    });
    upstream.end();
  } catch {
    socket.destroy();
  }
});
try {
  let banner = '';
  await new Promise((ok, no) => {
    dev.once('error', no);
    const timer = setTimeout(() => no(Error('startup timeout')), 150000);
    timer.unref();
    dev.once('exit', () => no(Error('startup')));
    dev.stdout.on('data', (x) => {
      if (apiKey) return;
      banner += x;
      if (banner.includes('Press Ctrl-C to stop everything.')) {
        clearTimeout(timer);
        ok();
      }
    });
  });
  apiKey = readFileSync(resolve(scratch, 'dev-key'), 'utf8').trim();
  console.log('Ready: local NATS, broker, subprocess worker and WebSocket gateway');
  stage = 'gateway session';
  client = await SandboxWsClient.connect({ gatewayHttpUrl: http, gatewayWsUrl: http.replace('http:', 'ws:'), apiKey });
  stage = 'lease';
  sandbox = await Sandbox.create(client, {
    tenant: tenantId('dev'),
    providerPref: ['subprocess'],
    timeoutMs: 45000,
    image: { kind: 'registry', reference: { registry: '', repository: agent } },
  });
  stage = 'broker active lease';
  const running = async () =>
    (await client.listLeases()).leases.some((r) => r.lease_id === sandbox.sandboxId && r.state === 'running');
  if (!(await running())) throw Error();
  stage = 'replica';
  const address = local + ':' + (await port());
  replica = spawn(
    bin + '/trogon-sandbox-ws-gateway',
    ['--listen', address, '--nats-url', 'nats://' + local + ':' + nats, '--metrics-addr', local + ':0'],
    { env: { PATH: process.env.PATH }, stdio: 'ignore' },
  );
  await once(replica, 'spawn');
  const delay = (ms) => new Promise((ok) => setTimeout(ok, ms));
  for (let i = 0; ; i++) {
    if (i === 50) throw Error();
    if (replica.exitCode !== null || replica.signalCode !== null) throw Error();
    try {
      const response = await fetch('http://' + address + '/', { signal: AbortSignal.timeout(1000) });
      await response.body?.cancel();
      break;
    } catch {
      await delay(200);
    }
  }
  other = await SandboxWsClient.connect({
    gatewayHttpUrl: 'http://' + address,
    gatewayWsUrl: 'ws://' + address,
    apiKey,
  });
  stage = 'open';
  const term = await other.openTerminal({ lease_id: sandbox.sandboxId, cols: 80, rows: 24, persistent: true });
  const nonce = randomBytes(12).toString('hex');
  async function probe(c, t, phase) {
    const setup = phase === 'initial' ? 'state=' + nonce + '; ' : '';
    await c.terminalInput(t.terminalId, Buffer.from(setup + "printf '" + phase + ':%s:%s:end\\n\' "$state" "$$"\n'));
    let data = '';
    const pattern = new RegExp(phase + ':' + nonce + ':([0-9]+):end');
    const timeout = new Promise((_, no) => setTimeout(() => no(Error()), 8000).unref());
    for (;;) {
      const { done, value } = await Promise.race([t.events.next(), timeout]);
      if (done) throw Error();
      if (value.type === 'data') data += Buffer.from(value.data, 'base64').toString();
      const match = pattern.exec(data);
      if (match) return match[1];
    }
  }
  stage = 'initial shell';
  const pid = await probe(other, term, 'initial');
  const stopped = once(replica, 'exit');
  if (!replica.kill('SIGKILL')) throw Error();
  const [, signal] = await stopped;
  if (signal !== 'SIGKILL') throw Error();
  // Leave the old owner's eight-second claim time to expire.
  await delay(9100);
  stage = 'recovery';
  const recovered = await client.attachTerminal({
    lease_id: sandbox.sandboxId,
    terminal_id: term.terminalId,
    read_only: false,
  });
  stage = 'shell continuity';
  if ((await probe(client, recovered, 'recovered')) !== pid) throw Error();
  await client.terminalDetach(term.terminalId);
  console.log('PASS abrupt gateway loss, replacement gateway, same shell PID and in-memory state');
  edge.listen(0, local);
  await once(edge, 'listening');
  origin = 'http://' + local + ':' + edge.address().port;
  stage = 'handoff';
  await check({
    HANDOFF_ORIGIN: origin,
    HANDOFF_COOKIE_A: a,
    HANDOFF_COOKIE_B: b,
    HANDOFF_LEASE_ID: sandbox.sandboxId,
    HANDOFF_TERMINAL_ID: term.terminalId,
    HANDOFF_EXPIRES_AT_MS: String(sandbox.deadline.getTime()),
  });
  stage = 'broker lease retirement';
  for (let i = 0; i < 20 && (await running()); i++) await delay(250);
  if (await running()) throw Error();
  console.log('PASS authenticated clients, same shell, replay, exclusive input, expiry and post-expiry denial');
} catch (e) {
  console.log(
    'FAIL',
    stage,
    stage === 'handoff' && e.message?.startsWith('Terminal handoff failed') ? e.message : e?.name,
    e?.code?.match?.(/^[a-z_]+$/)?.[0],
  );

  process.exitCode = 1;
} finally {
  for (const socket of active) socket.destroy();
  edge.close();
  if (sandbox && process.exitCode)
    await sandbox.delete().catch(() => console.warn('Lease cleanup deferred to stack shutdown'));
  other?.close();
  replica?.kill();
  client?.close();
  if (dev.pid && dev.exitCode === null && dev.signalCode === null) {
    const done = once(dev, 'exit');
    dev.kill('SIGINT');
    await done;
  }
  rmSync(scratch, { recursive: true, force: true });
}
