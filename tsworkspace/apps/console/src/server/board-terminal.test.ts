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
import { terminalRecheckMs } from './board-terminal';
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

async function consoleServer(
  mode: 'oidc' | 'trusted-proxy',
  upstream: URL | undefined,
  terminal?: URL,
  direct: { relayPort?: number; sandboxApiKey?: string } = {},
) {
  const relayPort = direct.relayPort ?? 65000;
  const handler = providerConsole({
    features: new Set(['provider-settings', 'board'] as const),
    dist,
    origin,
    relayPort,
    authMode: mode,
    boardUpstream: upstream,
    boardTerminalUpstream: terminal,
    sandboxApiKey: direct.sandboxApiKey,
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
      '/v1/ws?session=',
      '/v1/ws?session=bad%20tag',
      '/v1/ws?session=tag_1&session=tag_2',
      '/v1/ws?session=tag_1&x=1',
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

const consoleCookie = '__Host-trogon_console=' + 'A'.repeat(43);
const sandboxKey = 'sandbox-key-0123456789';

function personToken(expiresInSeconds: number) {
  const claims = { iss: 'https://idp.example', sub: 'person-1', exp: Math.floor(Date.now() / 1000) + expiresInSeconds };
  return `e30.${Buffer.from(JSON.stringify(claims)).toString('base64url')}.c2ln`;
}

// The relay releases the signed-in person's token to the Console server only, as in direct sign-in.
async function relayFor(token: string | undefined) {
  const server = createServer((_req, res) => {
    if (token === undefined) return res.writeHead(401).end();
    res.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify({ token }));
  });
  return listen(server);
}

// A sandbox gateway that mints sessions for the operator key and accepts the WebSocket with the session token.
async function sandboxGateway(mint: { status?: number; expiresInSeconds?: number } = {}) {
  const minted: IncomingHttpHeaders[] = [];
  const seen: { url?: string; headers: IncomingHttpHeaders }[] = [];
  const received: Buffer[] = [];
  const server = createServer((req, res) => {
    if (req.method !== 'POST' || req.url !== '/v1/sessions') return res.writeHead(404).end();
    minted.push(req.headers);
    if (mint.status !== undefined) return res.writeHead(mint.status).end();
    const expiresAt = Date.now() / 1000 + (mint.expiresInSeconds ?? 600);
    res
      .writeHead(201, { 'Content-Type': 'application/json' })
      .end(JSON.stringify({ token: 'f'.repeat(64), expires_at: expiresAt }));
  });
  server.on('upgrade', (req, socket) => {
    seen.push({ url: req.url, headers: req.headers });
    sockets.add(socket);
    const accept = createHash('sha1')
      .update(`${req.headers['sec-websocket-key']}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`)
      .digest('base64');
    socket.write(
      `HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`,
    );
    socket.on('data', (data: Buffer) => received.push(data));
  });
  const port = await listen(server);
  return { minted, seen, received, upstream: new URL(`http://127.0.0.1:${port}`) };
}

describe('Board terminal in direct sign-in mode', () => {
  it('attaches a sandbox session minted server side for a signed-in person, never a page credential', async () => {
    const gateway = await sandboxGateway();
    const relayPort = await relayFor(personToken(3600));
    const port = await consoleServer('oidc', undefined, gateway.upstream, { relayPort, sandboxApiKey: sandboxKey });
    const result = await upgrade(port, {
      ...handshake,
      cookie: consoleCookie,
      authorization: 'Bearer page.minted.token',
      'sec-websocket-protocol': 'bearer.page-token',
    });
    expect(result.status).toBe(101);
    expect(gateway.minted).toHaveLength(1);
    expect(gateway.minted[0]['x-sandbox-api-key']).toBe(sandboxKey);
    expect(gateway.minted[0].cookie).toBeUndefined();
    expect(gateway.seen).toHaveLength(1);
    expect(gateway.seen[0].headers.authorization).toBe(`Bearer ${'f'.repeat(64)}`);
    expect(gateway.seen[0].headers['x-sandbox-api-key']).toBeUndefined();
    expect(gateway.seen[0].headers['sec-websocket-protocol']).toBeUndefined();
    expect(gateway.seen[0].headers.cookie).toBeUndefined();
  });

  it('asks to sign in without minting a session when there is no live or unexpired sign-in', async () => {
    const gateway = await sandboxGateway();
    for (const [token, cookie] of [
      [personToken(3600), undefined],
      [undefined, consoleCookie],
      [personToken(-60), consoleCookie],
    ] as const) {
      const relayPort = await relayFor(token);
      const port = await consoleServer('oidc', undefined, gateway.upstream, { relayPort, sandboxApiKey: sandboxKey });
      const headers = cookie === undefined ? handshake : { ...handshake, cookie };
      expect((await upgrade(port, headers)).status).toBe(401);
    }
    expect(gateway.minted).toHaveLength(0);
    expect(gateway.seen).toHaveLength(0);
  });

  it('answers 502 when the sandbox gateway will not mint a session', async () => {
    const gateway = await sandboxGateway({ status: 401 });
    const relayPort = await relayFor(personToken(3600));
    const port = await consoleServer('oidc', undefined, gateway.upstream, { relayPort, sandboxApiKey: sandboxKey });
    expect((await upgrade(port, { ...handshake, cookie: consoleCookie })).status).toBe(502);
    expect(gateway.seen).toHaveLength(0);
  });

  it('closes the socket when the shorter of the sign-in and the sandbox session ends', async () => {
    const gateway = await sandboxGateway({ expiresInSeconds: 0.3 });
    const relayPort = await relayFor(personToken(3600));
    const port = await consoleServer('oidc', undefined, gateway.upstream, { relayPort, sandboxApiKey: sandboxKey });
    const result = await upgrade(port, { ...handshake, cookie: consoleCookie });
    expect(result.status).toBe(101);
    await once(result.socket as Duplex, 'close');
  });
});

describe('Board terminal opened by a sign-in that has since ended', () => {
  // The relay stops releasing the person's token once they sign out or another sign-in replaces the session.
  async function endingSession() {
    let live = true;
    const relayPort = await listen(
      createServer((_req, res) => {
        if (!live) return res.writeHead(401).end();
        res.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify({ token: personToken(3600) }));
      }),
    );
    return { relayPort, end: () => (live = false) };
  }

  async function openTerminal(relayPort: number) {
    const gateway = await sandboxGateway();
    const port = await consoleServer('oidc', undefined, gateway.upstream, { relayPort, sandboxApiKey: sandboxKey });
    const { status, socket } = await upgrade(port, { ...handshake, cookie: consoleCookie });
    expect(status).toBe(101);
    return { page: socket as Duplex, received: gateway.received };
  }

  it('passes input on in order while the sign-in lasts, and closes instead of passing more once it ended', async () => {
    const session = await endingSession();
    const { page, received } = await openTerminal(session.relayPort);
    for (const line of ['one;', 'two;', 'three;']) page.write(line);
    await vi.waitFor(() => expect(Buffer.concat(received).toString()).toBe('one;two;three;'));

    session.end();
    const closed = once(page, 'close');
    page.write('late;');
    await closed;
    expect(Buffer.concat(received).toString()).toBe('one;two;three;');
  });

  it('closes a terminal that only shows output', async () => {
    vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
    try {
      const session = await endingSession();
      const { page } = await openTerminal(session.relayPort);
      await vi.advanceTimersByTimeAsync(terminalRecheckMs);
      expect(page.destroyed).toBe(false);
      session.end();
      const closed = once(page, 'close');
      await vi.advanceTimersByTimeAsync(terminalRecheckMs);
      await closed;
    } finally {
      vi.useRealTimers();
    }
  });
});

describe('Board terminal from a tab whose session was replaced', () => {
  it('refuses a stale tag behind a trusted proxy and never sends the tag upstream', async () => {
    const { seen, upstream } = await upstreamServer();
    const checked: IncomingHttpHeaders[] = [];
    const relayPort = await listen(
      createServer((req, res) => {
        checked.push(req.headers);
        if (req.url !== '/auth/session') return res.writeHead(500).end();
        if (req.headers['trogonai-session'] !== 'tag_2')
          return res.writeHead(409, { 'TrogonAI-Session': 'mismatch' }).end();
        res.writeHead(200, { 'Content-Type': 'application/json' }).end('{}');
      }),
    );
    const port = await consoleServer('trusted-proxy', upstream, undefined, { relayPort });
    const headers = { ...handshake, authorization: jwt };
    expect((await upgrade(port, headers, '/v1/ws?session=tag_1')).status).toBe(409);
    expect(seen).toHaveLength(0);
    expect(checked[0].authorization).toBe(jwt);
    expect((await upgrade(port, headers, '/v1/ws?session=tag_2')).status).toBe(101);
    expect(seen).toHaveLength(1);
    expect(seen[0].url).toBe('/v1/ws');
  });

  it('refuses a stale tag in direct sign-in without minting a sandbox session', async () => {
    const gateway = await sandboxGateway();
    const relayPort = await relayFor(personToken(3600));
    const port = await consoleServer('oidc', undefined, gateway.upstream, { relayPort, sandboxApiKey: sandboxKey });
    const tag = createHash('sha256').update(`trogonai.console.board-session.v1\0${consoleCookie}`).digest('base64url');
    const replaced = '__Host-trogon_console=' + 'B'.repeat(43);
    expect((await upgrade(port, { ...handshake, cookie: replaced }, `/v1/ws?session=${tag}`)).status).toBe(409);
    expect(gateway.minted).toHaveLength(0);
    expect(gateway.seen).toHaveLength(0);
    expect((await upgrade(port, { ...handshake, cookie: consoleCookie }, `/v1/ws?session=${tag}`)).status).toBe(101);
    expect(gateway.seen[0].url).toBe('/v1/ws');
  });
});

describe('Board terminal with local token entry', () => {
  it('attaches the pasted token held by the server', async () => {
    const terminal = await upstreamServer();
    const localOAuth = {
      handle: vi.fn<RequestListener>((_, res) => res.writeHead(500).end()),
      session: vi.fn(async () => ({ status: 204, seconds: '3600' }) as const),
    };
    const board = localBoardGateway(
      {
        TROGONAI_BOARD_UPSTREAM_URL: terminal.upstream.origin,
        TROGONAI_BOARD_TERMINAL_UPSTREAM_URL: terminal.upstream.origin,
        TROGONAI_BOARD_TOKEN_ENTRY: 'local-development',
      },
      origin,
    );
    const handler = providerConsole({ dist, origin, localOAuth, gateway: '172.16.0.1', board });
    const server = createServer(handler);
    server.on('upgrade', handler.upgrade);
    const port = await listen(server);
    expect((await upgrade(port, handshake)).status).toBe(401);
    const save = request({
      host: '127.0.0.1',
      port,
      method: 'POST',
      path: '/board/token',
      headers: { host: new URL(origin).host, origin, 'content-type': 'application/json' },
    });
    save.end(JSON.stringify({ token: 'aaa.bbb.ccc' }));
    const [saved] = await once(save, 'response');
    saved.resume();
    expect(saved.statusCode).toBe(204);
    const cookie = String(saved.headers['set-cookie']?.[0]).split(';')[0];
    expect((await upgrade(port, { ...handshake, cookie })).status).toBe(101);
    expect(terminal.seen[0].headers.authorization).toBe('Bearer aaa.bbb.ccc');
    expect(terminal.seen[0].headers.cookie).toBeUndefined();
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
