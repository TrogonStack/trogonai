import { createHash } from 'node:crypto';
import { once } from 'node:events';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import {
  createServer,
  request,
  type IncomingHttpHeaders,
  type OutgoingHttpHeaders,
  type RequestListener,
} from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import type { Duplex } from 'node:stream';

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { boardTerminalUpstream, localBoardGateway } from './board-gateway';
import { providerConsole } from './provider-console';

const origin = 'https://localhost:8443';
const jwt = 'Bearer aaa.bbb.ccc';
const key = Buffer.from('board-terminal-test').toString('base64');
const handshake: OutgoingHttpHeaders = {
  host: new URL(origin).host,
  origin,
  connection: 'Upgrade',
  upgrade: 'websocket',
  'sec-websocket-key': key,
  'sec-websocket-version': '13',
};
const servers = new Set<ReturnType<typeof createServer>>();
const sockets = new Set<Duplex>();

let dist: string;

beforeEach(() => {
  dist = mkdtempSync(join(tmpdir(), 'console-terminal-'));
  mkdirSync(join(dist, 'assets'));
  writeFileSync(join(dist, 'index.html'), '<head></head><main>Settings</main>');
  writeFileSync(join(dist, 'assets', 'index-test.js'), 'export {}');
  writeFileSync(join(dist, 'assets', 'settings-test.js'), 'export {}');
  mkdirSync(join(dist, '.vite'));
  writeFileSync(
    join(dist, '.vite', 'manifest.json'),
    JSON.stringify({
      'index.html': { file: 'assets/index-test.js' },
      'src/features/provider-settings/provider-settings.tsx': { file: 'assets/settings-test.js' },
      'src/board-console.tsx': { file: 'assets/board-entry-test.js' },
    }),
  );
});

afterEach(() => {
  rmSync(dist, { recursive: true, force: true });
  for (const socket of sockets) socket.destroy();
  sockets.clear();
  for (const server of servers) {
    server.close();
    server.closeAllConnections();
  }
  servers.clear();
});

async function listen(server: ReturnType<typeof createServer>) {
  servers.add(server);
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const address = server.address();
  if (!address || typeof address === 'string') throw new Error('Expected loopback');
  return address.port;
}

// An upstream that accepts every WebSocket upgrade and echoes the bytes it receives.
async function upstreamServer(refuse?: number) {
  const seen: { url?: string; headers: IncomingHttpHeaders }[] = [];
  const server = createServer((_req, res) => res.writeHead(404).end());
  server.on('upgrade', (req, socket) => {
    seen.push({ url: req.url, headers: req.headers });
    sockets.add(socket);
    if (refuse) return socket.end(`HTTP/1.1 ${refuse} Refused\r\nContent-Length: 0\r\n\r\n`);
    const accept = createHash('sha1')
      .update(`${req.headers['sec-websocket-key']}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`)
      .digest('base64');
    socket.write(
      `HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\nSet-Cookie: upstream=1\r\n\r\n`,
    );
    socket.on('data', (data) => socket.write(data));
  });
  const port = await listen(server);
  return { seen, upstream: new URL(`http://127.0.0.1:${port}`) };
}

async function consoleServer(mode: 'oidc' | 'trusted-proxy', upstream: URL | undefined, terminal?: URL) {
  const relayPort = 65000;
  const handler = providerConsole({
    features: new Set(['provider-settings', 'board'] as const),
    dist,
    origin,
    relayPort,
    authMode: mode,
    boardUpstream: upstream,
    boardTerminalUpstream: terminal,
  });
  const server = createServer(handler);
  server.on('upgrade', handler.upgrade);
  return listen(server);
}

// The local Compose Console, which holds the Board development token and checks its own session first.
async function composeServer(upstream: URL, signedIn = true, terminal?: URL) {
  const localOAuth = {
    handle: vi.fn<RequestListener>((_, res) => res.writeHead(500).end()),
    session: vi.fn(async () => (signedIn ? ({ status: 204, seconds: '3600' } as const) : ({ status: 401 } as const))),
  };
  const board = localBoardGateway(
    {
      TROGONAI_BOARD_UPSTREAM_URL: upstream.origin,
      TROGONAI_BOARD_TERMINAL_UPSTREAM_URL: terminal?.origin,
      TROGONAI_BOARD_DEV_TOKEN: 'dev-0123456789abcdef',
    },
    origin,
  );
  const handler = providerConsole({
    features: new Set(['provider-settings', 'board'] as const),
    dist,
    origin,
    localOAuth,
    gateway: '172.16.0.1',
    board,
  });
  const server = createServer(handler);
  server.on('upgrade', handler.upgrade);
  return listen(server);
}

type Outcome = { status: number; headers: IncomingHttpHeaders; socket?: Duplex };

function upgrade(port: number, headers: OutgoingHttpHeaders, path = '/v1/ws', method = 'GET') {
  return new Promise<Outcome>((resolve, reject) => {
    const call = request({ host: '127.0.0.1', port, method, path, headers, agent: false });
    call.once('upgrade', (reply, socket) => {
      sockets.add(socket);
      resolve({ status: reply.statusCode as number, headers: reply.headers, socket });
    });
    call.once('response', (reply) => {
      reply.resume();
      resolve({ status: reply.statusCode as number, headers: reply.headers });
    });
    call.once('error', reject);
    call.end();
  });
}

describe('Board terminal WebSocket forwarding', () => {
  it('upgrades the terminal path with one validated bearer and pipes bytes both ways', async () => {
    const { seen, upstream } = await upstreamServer();
    const port = await consoleServer('trusted-proxy', upstream);
    const result = await upgrade(port, {
      ...handshake,
      authorization: jwt,
      cookie: 'console_session=secret',
      'x-forwarded-for': '203.0.113.9',
      'sec-websocket-extensions': 'permessage-deflate',
      'sec-websocket-protocol': 'terminal',
    });
    expect(result.status).toBe(101);
    expect(result.headers['sec-websocket-accept']).toBe(
      createHash('sha1').update(`${key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`).digest('base64'),
    );
    expect(result.headers['set-cookie']).toBeUndefined();
    expect(seen).toHaveLength(1);
    expect(seen[0].url).toBe('/v1/ws');
    expect(seen[0].headers.authorization).toBe(jwt);
    expect(seen[0].headers.cookie).toBeUndefined();
    expect(seen[0].headers['x-forwarded-for']).toBeUndefined();
    expect(seen[0].headers['sec-websocket-extensions']).toBeUndefined();
    expect(seen[0].headers['sec-websocket-protocol']).toBe('terminal');
    const echoed = once(result.socket as Duplex, 'data');
    (result.socket as Duplex).write('ping');
    expect((await echoed)[0].toString()).toBe('ping');
  });

  it('never accepts a credential from the page: the page bearer is ignored in local development', async () => {
    const { seen, upstream } = await upstreamServer();
    const port = await composeServer(upstream);
    const result = await upgrade(port, { ...handshake, authorization: 'Bearer page.minted.token' });
    expect(result.status).toBe(101);
    expect(seen[0].headers.authorization).toBe('Bearer dev-0123456789abcdef');
  });

  it('opens a local development terminal only for a signed-in Console session', async () => {
    const { seen, upstream } = await upstreamServer();
    const port = await composeServer(upstream, false);
    expect((await upgrade(port, handshake)).status).toBe(401);
    expect(seen).toHaveLength(0);
  });

  it('refuses every other path and method without reaching Board', async () => {
    const { seen, upstream } = await upstreamServer();
    const port = await consoleServer('trusted-proxy', upstream);
    for (const path of [
      '/v1/ws/',
      '/v1/ws?x=1',
      '/v1alpha1/boards',
      '/trogonai.board.v1alpha1.BoardService/ListIssues',
      '/',
    ]) {
      expect((await upgrade(port, { ...handshake, authorization: jwt }, path)).status).toBe(404);
    }
    expect((await upgrade(port, { ...handshake, authorization: jwt }, '/v1/ws', 'POST')).status).toBe(400);
    expect(seen).toHaveLength(0);
  });

  it('rejects a missing or foreign Origin', async () => {
    const { seen, upstream } = await upstreamServer();
    const port = await consoleServer('trusted-proxy', upstream);
    const { origin: _origin, ...withoutOrigin } = handshake;
    expect((await upgrade(port, { ...withoutOrigin, authorization: jwt })).status).toBe(403);
    expect((await upgrade(port, { ...handshake, origin: 'https://evil.example', authorization: jwt })).status).toBe(
      403,
    );
    expect(
      (
        await upgrade(port, {
          ...handshake,
          origin: [origin, origin],
          authorization: jwt,
        } as unknown as OutgoingHttpHeaders)
      ).status,
    ).toBe(403);
    expect(seen).toHaveLength(0);
  });

  it('rejects a cross-site or same-site upgrade even when it names the Console origin', async () => {
    const { seen, upstream } = await upstreamServer();
    const port = await consoleServer('trusted-proxy', upstream);
    for (const site of ['cross-site', 'same-site']) {
      expect((await upgrade(port, { ...handshake, 'sec-fetch-site': site, authorization: jwt })).status).toBe(403);
    }
    expect(seen).toHaveLength(0);
  });

  it('rejects a missing, malformed or repeated credential', async () => {
    const { seen, upstream } = await upstreamServer();
    const port = await consoleServer('trusted-proxy', upstream);
    expect((await upgrade(port, handshake)).status).toBe(401);
    for (const authorization of ['Bearer nope', 'Basic aaa.bbb.ccc', [jwt, jwt]]) {
      expect((await upgrade(port, { ...handshake, authorization } as unknown as OutgoingHttpHeaders)).status).toBe(401);
    }
    expect(seen).toHaveLength(0);
  });

  it('rejects a request that is not a complete WebSocket handshake', async () => {
    const { seen, upstream } = await upstreamServer();
    const port = await consoleServer('trusted-proxy', upstream);
    const { 'sec-websocket-key': _key, ...withoutKey } = handshake;
    expect((await upgrade(port, { ...withoutKey, authorization: jwt })).status).toBe(400);
    expect((await upgrade(port, { ...handshake, upgrade: 'h2c', authorization: jwt })).status).toBe(400);
    expect(seen).toHaveLength(0);
  });

  it('rejects a Host that is not the Console host', async () => {
    const { seen, upstream } = await upstreamServer();
    const port = await consoleServer('trusted-proxy', upstream);
    expect((await upgrade(port, { ...handshake, host: 'evil.example', authorization: jwt })).status).toBe(403);
    expect(seen).toHaveLength(0);
  });

  it('is unavailable when Board is not configured or the sign-in mode holds no Board credential', async () => {
    const { seen, upstream } = await upstreamServer();
    expect(
      (await upgrade(await consoleServer('trusted-proxy', undefined), { ...handshake, authorization: jwt })).status,
    ).toBe(503);
    expect((await upgrade(await consoleServer('oidc', upstream), { ...handshake, authorization: jwt })).status).toBe(
      503,
    );
    expect(seen).toHaveLength(0);
  });

  it('relays an upstream refusal as a refusal and a dead upstream as 502', async () => {
    const { upstream } = await upstreamServer(401);
    expect(
      (await upgrade(await consoleServer('trusted-proxy', upstream), { ...handshake, authorization: jwt })).status,
    ).toBe(401);
    const dead = createServer();
    const deadPort = await listen(dead);
    dead.close();
    dead.closeAllConnections();
    const port = await consoleServer('trusted-proxy', new URL(`http://127.0.0.1:${deadPort}`));
    expect((await upgrade(port, { ...handshake, authorization: jwt })).status).toBe(502);
  });

  it('forwards only the WebSocket to the terminal upstream when one is set, with the same credential rules', async () => {
    const board = await upstreamServer();
    const terminal = await upstreamServer();
    const port = await consoleServer('trusted-proxy', board.upstream, terminal.upstream);
    expect((await upgrade(port, { ...handshake, authorization: jwt })).status).toBe(101);
    expect(terminal.seen).toHaveLength(1);
    expect(terminal.seen[0].url).toBe('/v1/ws');
    expect(terminal.seen[0].headers.authorization).toBe(jwt);
    expect(board.seen).toHaveLength(0);
    expect((await upgrade(port, handshake)).status).toBe(401);
    expect((await upgrade(port, { ...handshake, origin: 'https://evil.example', authorization: jwt })).status).toBe(
      403,
    );
    expect(terminal.seen).toHaveLength(1);
  });

  it('falls back to the Board upstream when no terminal upstream is set', async () => {
    const board = await upstreamServer();
    const port = await consoleServer('trusted-proxy', board.upstream);
    expect((await upgrade(port, { ...handshake, authorization: jwt })).status).toBe(101);
    expect(board.seen).toHaveLength(1);
  });

  it('forwards the terminal with only a terminal upstream, but never without a Board credential', async () => {
    const terminal = await upstreamServer();
    expect(
      (
        await upgrade(await consoleServer('trusted-proxy', undefined, terminal.upstream), {
          ...handshake,
          authorization: jwt,
        })
      ).status,
    ).toBe(101);
    expect(
      (await upgrade(await consoleServer('oidc', undefined, terminal.upstream), { ...handshake, authorization: jwt }))
        .status,
    ).toBe(503);
    expect(terminal.seen).toHaveLength(1);
  });

  it('uses the terminal upstream in local development', async () => {
    const board = await upstreamServer();
    const terminal = await upstreamServer();
    const port = await composeServer(board.upstream, true, terminal.upstream);
    expect((await upgrade(port, handshake)).status).toBe(101);
    expect(terminal.seen[0].headers.authorization).toBe('Bearer dev-0123456789abcdef');
    expect(board.seen).toHaveLength(0);
  });
});

describe('Board terminal upstream setting', () => {
  it('is optional and follows the Board upstream rules', () => {
    expect(boardTerminalUpstream(undefined)).toBeUndefined();
    expect(boardTerminalUpstream('')).toBeUndefined();
    expect(boardTerminalUpstream('https://sandbox-ws.internal')?.origin).toBe('https://sandbox-ws.internal');
    expect(boardTerminalUpstream('http://127.0.0.1:8443')?.origin).toBe('http://127.0.0.1:8443');
    expect(boardTerminalUpstream('http://sandbox-ws-gateway:8443')?.hostname).toBe('sandbox-ws-gateway');
    for (const value of [
      'sandbox.internal',
      'ftp://sandbox.internal',
      'http://sandbox.example.com',
      'https://user:pass@sandbox.internal',
      'https://sandbox.internal/v1/ws',
      'https://sandbox.internal/?a=1',
      'https://sandbox.internal/#x',
    ]) {
      expect(() => boardTerminalUpstream(value), value).toThrow(/TROGONAI_BOARD_TERMINAL_UPSTREAM_URL/);
    }
  });
});
