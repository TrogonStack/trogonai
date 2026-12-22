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

import { board } from '@trogonai/proto';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import {
  boardAttachmentLimit,
  boardMethods,
  boardPaths,
  boardServiceName,
  boardUpstream,
  localBoardGateway,
} from './board-gateway';
import { providerConsole } from './provider-console';

const origin = 'https://localhost:8443';
const jwt = 'Bearer aaa.bbb.ccc';
const listMethod = `/${boardServiceName}/ListIssues`;
const servers = new Set<ReturnType<typeof createServer>>();
let dist: string;

beforeEach(() => {
  dist = mkdtempSync(join(tmpdir(), 'console-board-'));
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
  for (const server of servers) {
    server.close();
    server.closeAllConnections();
  }
  servers.clear();
  rmSync(dist, { recursive: true, force: true });
});

async function listen(handler: RequestListener) {
  const server = createServer(handler).listen(0, '127.0.0.1');
  servers.add(server);
  await once(server, 'listening');
  const address = server.address();
  if (!address || typeof address === 'string') throw new Error('Expected loopback');
  return address.port;
}

type Seen = { method?: string; url?: string; headers: IncomingHttpHeaders; body: string };

async function boardUpstreamServer(
  reply: (seen: Seen) => { status: number; body: string; headers?: OutgoingHttpHeaders },
) {
  const calls: Seen[] = [];
  const port = await listen(async (req, res) => {
    let body = '';
    for await (const part of req) body += part;
    const seen = { method: req.method, url: req.url, headers: req.headers, body };
    calls.push(seen);
    const { status, body: text, headers } = reply(seen);
    res.writeHead(status, { 'Content-Type': 'application/json', ...headers }).end(text);
  });
  return { calls, upstream: new URL(`http://127.0.0.1:${port}`) };
}

function client(port: number) {
  return async (method: string, path: string, headers: OutgoingHttpHeaders = {}, body = '') => {
    const req = request({
      host: '127.0.0.1',
      port,
      method,
      path,
      headers: { host: new URL(origin).host, ...headers },
    });
    req.end(body);
    const [reply] = await once(req, 'response');
    let text = '';
    for await (const part of reply) text += part;
    return { status: reply.statusCode as number, headers: reply.headers, text };
  };
}

async function consoleFor(mode: 'oidc' | 'trusted-proxy', upstream: URL | undefined, relay?: RequestListener) {
  // In trusted-proxy mode the relay port is never reached by Board calls. Direct sign-in asks it for the token.
  const relayPort = await listen(relay ?? ((_req, res) => res.writeHead(500).end()));
  return client(
    await listen(
      providerConsole({
        features: new Set(['provider-settings', 'board']),
        dist,
        origin,
        relayPort,
        authMode: mode,
        boardUpstream: upstream,
      }),
    ),
  );
}

const post = { origin, 'content-type': 'application/json', 'connect-protocol-version': '1' };

describe('Board allowlist', () => {
  it('is exactly the methods of the generated BoardService descriptor', () => {
    expect(board.BoardService.typeName).toBe(boardServiceName);
    const generated = board.BoardService.methods.map((method) => method.name).sort();
    expect([...boardMethods].sort()).toEqual(generated);
    expect(boardPaths.size).toBe(generated.length);
  });
});

describe('Board forwarding in trusted-proxy mode', () => {
  it('forwards an allowlisted call with one validated bearer and nothing ambient', async () => {
    const { calls, upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{"issues":[]}' }));
    const call = await consoleFor('trusted-proxy', upstream);
    const result = await call(
      'POST',
      listMethod,
      {
        ...post,
        authorization: jwt,
        cookie: 'session=secret; __Host-trogon_connector_oauth=x',
        'trogonai-session': 'tag_1',
        'x-forwarded-for': '203.0.113.9',
      },
      '{"boardId":"brd-1"}',
    );
    expect(result.status).toBe(200);
    expect(result.text).toBe('{"issues":[]}');
    expect(calls).toHaveLength(1);
    expect(calls[0].method).toBe('POST');
    expect(calls[0].url).toBe(listMethod);
    expect(calls[0].body).toBe('{"boardId":"brd-1"}');
    expect(calls[0].headers.authorization).toBe(jwt);
    expect(calls[0].headers['board-session']).toBe('tag_1');
    expect(calls[0].headers.cookie).toBeUndefined();
    expect(calls[0].headers.origin).toBeUndefined();
    expect(calls[0].headers['x-forwarded-for']).toBeUndefined();
    expect(calls[0].headers['trogonai-session']).toBeUndefined();
  });

  it('never returns Board cookies or redirects to the page', async () => {
    const { upstream } = await boardUpstreamServer(() => ({
      status: 302,
      body: '',
      headers: { 'Set-Cookie': 'a=b', Location: 'https://evil.example' },
    }));
    const call = await consoleFor('trusted-proxy', upstream);
    const result = await call('POST', listMethod, { ...post, authorization: jwt });
    expect(result.status).toBe(302);
    expect(result.headers['set-cookie']).toBeUndefined();
    expect(result.headers.location).toBeUndefined();
  });

  it('passes upstream errors through unchanged', async () => {
    const { upstream } = await boardUpstreamServer(() => ({
      status: 401,
      body: '{"code":"unauthenticated","message":"credential verification failed"}',
    }));
    const call = await consoleFor('trusted-proxy', upstream);
    const result = await call('POST', listMethod, { ...post, authorization: jwt });
    expect(result.status).toBe(401);
    expect(result.text).toContain('credential verification failed');
  });

  it('answers 404 for a path outside the allowlist without reaching Board', async () => {
    const { calls, upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    const call = await consoleFor('trusted-proxy', upstream);
    for (const path of [
      `/${boardServiceName}/NotAMethod`,
      '/trogonai.board.v1alpha1.BoardService/',
      '/trogonai.board.v1.BoardService/ListIssues',
      '/v1alpha1/boards',
      '/v1/ws',
      `${listMethod}?x=1`,
      `${listMethod}/`,
      '/trogonai.board.v1alpha1.OtherService/ListIssues',
    ]) {
      expect((await call('POST', path, { ...post, authorization: jwt })).status).toBe(404);
    }
    expect(calls).toHaveLength(0);
  });

  it('answers 405 for a non-POST method on an allowlisted path', async () => {
    const { calls, upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    const call = await consoleFor('trusted-proxy', upstream);
    expect((await call('GET', listMethod, { authorization: jwt })).status).toBe(405);
    expect(calls).toHaveLength(0);
  });

  it('rejects a missing, malformed or repeated Authorization header before Board', async () => {
    const { calls, upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    const call = await consoleFor('trusted-proxy', upstream);
    for (const headers of [
      post,
      { ...post, authorization: 'Bearer not-a-jwt' },
      { ...post, authorization: 'Basic aaa.bbb.ccc' },
      { ...post, authorization: [jwt, jwt] },
      { ...post, authorization: ['Bearer a.b.c', 'Bearer d.e.f'] },
    ] as OutgoingHttpHeaders[]) {
      const result = await call('POST', listMethod, headers);
      expect(result.status).toBe(401);
      expect(result.headers['trogonai-board-state']).toBe('sign-in-required');
    }
    expect(calls).toHaveLength(0);
  });

  it('rejects a call that does not come from the Console origin', async () => {
    const { calls, upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    const call = await consoleFor('trusted-proxy', upstream);
    const { origin: _origin, ...withoutOrigin } = post;
    expect((await call('POST', listMethod, { ...withoutOrigin, authorization: jwt })).status).toBe(403);
    expect(
      (await call('POST', listMethod, { ...post, origin: 'https://evil.example', authorization: jwt })).status,
    ).toBe(403);
    expect(calls).toHaveLength(0);
  });

  it('rejects a cross-site or same-site fetch even when it names the Console origin', async () => {
    const { calls, upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    const call = await consoleFor('trusted-proxy', upstream);
    for (const site of ['cross-site', 'same-site', 'none']) {
      expect((await call('POST', listMethod, { ...post, 'sec-fetch-site': site, authorization: jwt })).status).toBe(
        403,
      );
    }
    expect(calls).toHaveLength(0);
    expect(
      (await call('POST', listMethod, { ...post, 'sec-fetch-site': 'same-origin', authorization: jwt })).status,
    ).toBe(200);
    expect(calls).toHaveLength(1);
  });

  it('rejects a malformed or repeated session tag', async () => {
    const { calls, upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    const call = await consoleFor('trusted-proxy', upstream);
    for (const tag of ['bad tag', ['a', 'b']]) {
      const result = await call('POST', listMethod, { ...post, authorization: jwt, 'trogonai-session': tag });
      expect(result.status).toBe(409);
    }
    expect(calls).toHaveLength(0);
  });

  it('answers 502 when Board is unreachable', async () => {
    const dead = await listen((_req, res) => res.end());
    const [server] = [...servers].slice(-1);
    server.close();
    server.closeAllConnections();
    const call = await consoleFor('trusted-proxy', new URL(`http://127.0.0.1:${dead}`));
    const result = await call('POST', listMethod, { ...post, authorization: jwt });
    expect(result.status).toBe(502);
    expect(result.headers['trogonai-board-state']).toBe('unavailable');
  });
});

const consoleCookie = '__Host-trogon_console=' + 'A'.repeat(43);
const idToken = 'header.payload.signature';

type RelaySeen = { method?: string; url?: string; headers: IncomingHttpHeaders };

function credentialRelay(reply: (seen: RelaySeen) => { status: number; body?: string }) {
  const calls: RelaySeen[] = [];
  const listener: RequestListener = (req, res) => {
    const seen = { method: req.method, url: req.url, headers: req.headers };
    calls.push(seen);
    const { status, body } = reply(seen);
    res.writeHead(status, { 'Content-Type': 'application/json' }).end(body);
  };
  return { calls, listener };
}

describe('Board forwarding in direct sign-in mode', () => {
  it('attaches the signed-in persons own token, fetched from the relay with only the Console cookie', async () => {
    const { calls, upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{"issues":[]}' }));
    const relay = credentialRelay(() => ({ status: 200, body: JSON.stringify({ token: idToken }) }));
    const call = await consoleFor('oidc', upstream, relay.listener);
    const result = await call(
      'POST',
      listMethod,
      {
        ...post,
        authorization: 'Bearer forged.page.token',
        cookie: `other=1; ${consoleCookie}; __Host-trogon_connector_oauth=x`,
        'trogonai-session': 'tag_1',
      },
      '{"boardId":"brd-1"}',
    );
    expect(result.status).toBe(200);
    expect(result.text).toBe('{"issues":[]}');
    expect(relay.calls).toHaveLength(1);
    expect(relay.calls[0].method).toBe('POST');
    expect(relay.calls[0].url).toBe('/internal/board-credential');
    expect(relay.calls[0].headers.origin).toBe(origin);
    expect(relay.calls[0].headers.cookie).toBe(consoleCookie);
    expect(relay.calls[0].headers.authorization).toBeUndefined();
    expect(calls).toHaveLength(1);
    expect(calls[0].url).toBe(listMethod);
    expect(calls[0].body).toBe('{"boardId":"brd-1"}');
    expect(calls[0].headers.authorization).toBe(`Bearer ${idToken}`);
    expect(calls[0].headers.cookie).toBeUndefined();
    expect(calls[0].headers.origin).toBeUndefined();
    expect(calls[0].headers['board-session']).toBeUndefined();
  });

  it('asks to sign in without calling the relay or Board when there is no Console cookie', async () => {
    const { calls, upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    const relay = credentialRelay(() => ({ status: 200, body: JSON.stringify({ token: idToken }) }));
    const call = await consoleFor('oidc', upstream, relay.listener);
    for (const headers of [{}, { cookie: 'console_session=abc' }, { cookie: `${consoleCookie}; ${consoleCookie}` }]) {
      const result = await call('POST', listMethod, { ...post, ...headers });
      expect(result.status).toBe(401);
      expect(result.headers['trogonai-board-state']).toBe('sign-in-required');
    }
    expect(relay.calls).toHaveLength(0);
    expect(calls).toHaveLength(0);
  });

  it('asks to sign in when the relay has no live session', async () => {
    const { calls, upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    for (const status of [401, 403]) {
      const relay = credentialRelay(() => ({ status }));
      const call = await consoleFor('oidc', upstream, relay.listener);
      const result = await call('POST', listMethod, { ...post, cookie: consoleCookie });
      expect(result.status).toBe(401);
      expect(result.headers['trogonai-board-state']).toBe('sign-in-required');
    }
    expect(calls).toHaveLength(0);
  });

  it('reports the Board gateway as unavailable when the relay cannot release a usable token', async () => {
    const { calls, upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    for (const answer of [
      { status: 500 },
      { status: 200, body: 'not json' },
      { status: 200, body: JSON.stringify({ token: 'not a jwt' }) },
      { status: 200, body: JSON.stringify({}) },
    ]) {
      const relay = credentialRelay(() => answer);
      const call = await consoleFor('oidc', upstream, relay.listener);
      const result = await call('POST', listMethod, { ...post, cookie: consoleCookie });
      expect(result.status).toBe(502);
      expect(result.headers['trogonai-board-state']).toBe('unavailable');
      expect(result.text).not.toContain(idToken);
    }
    expect(calls).toHaveLength(0);
  });

  it('never lets the browser reach the relay credential endpoint', async () => {
    const relay = credentialRelay(() => ({ status: 200, body: JSON.stringify({ token: idToken }) }));
    const call = await consoleFor('oidc', undefined, relay.listener);
    for (const method of ['GET', 'POST']) {
      const result = await call(method, '/internal/board-credential', { origin, cookie: consoleCookie });
      expect(result.status).toBe(404);
      expect(result.text).not.toContain(idToken);
    }
    expect(relay.calls).toHaveLength(0);
  });
});

describe('Board states', () => {
  it('says plainly that Board is not configured when no upstream is set', async () => {
    const { calls } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    for (const mode of ['trusted-proxy', 'oidc'] as const) {
      const call = await consoleFor(mode, undefined);
      const result = await call('POST', listMethod, { ...post, authorization: jwt });
      expect(result.status).toBe(503);
      expect(result.headers['trogonai-board-state']).toBe('not-configured');
      expect(JSON.parse(result.text)).toEqual({
        code: 'unavailable',
        message: 'Board is not configured for this Console.',
      });
      const status = await call('GET', '/board/status');
      expect(JSON.parse(status.text)).toEqual({ state: 'not-configured', credentials: 'none', terminal: false });
    }
    expect(calls).toHaveLength(0);
  });

  it('reports ready, with a server-held credential and no terminal, in direct sign-in mode', async () => {
    const { upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    const call = await consoleFor('oidc', upstream);
    expect(JSON.parse((await call('GET', '/board/status')).text)).toEqual({
      state: 'ready',
      credentials: 'server',
      terminal: false,
    });
  });

  it('reports ready and the credential source in trusted-proxy mode', async () => {
    const { upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    const call = await consoleFor('trusted-proxy', upstream);
    const status = await call('GET', '/board/status');
    expect(status.status).toBe(200);
    expect(JSON.parse(status.text)).toEqual({ state: 'ready', credentials: 'proxy', terminal: true });
    expect((await call('POST', '/board/status', post)).status).toBe(405);
  });
});

describe('Board upstream setting', () => {
  it('accepts an origin and rejects anything that could redirect or leak the bearer', () => {
    expect(boardUpstream(undefined)).toBeUndefined();
    expect(boardUpstream('')).toBeUndefined();
    expect(boardUpstream('https://board.internal')?.origin).toBe('https://board.internal');
    expect(boardUpstream('http://127.0.0.1:8080')?.origin).toBe('http://127.0.0.1:8080');
    expect(boardUpstream('http://board.board-ns.svc.cluster.local:8080')?.port).toBe('8080');
    expect(boardUpstream('http://board:8080')?.hostname).toBe('board');
    for (const value of [
      'board.internal',
      'ftp://board.internal',
      'http://board.example.com',
      'https://user:pass@board.internal',
      'https://board.internal/base',
      'https://board.internal/?a=1',
      'https://board.internal/#x',
    ]) {
      expect(() => boardUpstream(value), value).toThrow(/TROGONAI_BOARD_UPSTREAM_URL/);
    }
  });
});

describe('local Compose Console', () => {
  async function compose(env: NodeJS.ProcessEnv, signedIn = true) {
    const localOAuth = {
      handle: vi.fn<RequestListener>((_, res) => res.writeHead(500).end()),
      session: vi.fn(async () => (signedIn ? ({ status: 204, seconds: '3600' } as const) : ({ status: 401 } as const))),
    };
    const board = localBoardGateway(env, origin);
    return client(
      await listen(
        providerConsole({
          features: new Set(['provider-settings', 'board']),
          dist,
          origin,
          localOAuth,
          gateway: '172.16.0.1',
          board,
        }),
      ),
    );
  }
  const json = { origin, 'content-type': 'application/json' };

  it('attaches the static token from the server environment, not from the page', async () => {
    const { calls, upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{"boards":[]}' }));
    const call = await compose({
      TROGONAI_BOARD_UPSTREAM_URL: upstream.origin,
      TROGONAI_BOARD_DEV_TOKEN: 'dev-0123456789abcdef',
    });
    const path = `/${boardServiceName}/ListBoards`;
    expect((await call('POST', path, { ...json, authorization: 'Bearer page.minted.token' }, '{}')).status).toBe(200);
    expect(calls[0].headers.authorization).toBe('Bearer dev-0123456789abcdef');
    expect((await call('POST', path, { ...json, origin: 'https://evil.example' }, '{}')).status).toBe(403);
    expect((await call('POST', path, { ...json, 'sec-fetch-site': 'cross-site' }, '{}')).status).toBe(403);
    expect((await call('POST', path, { ...json, 'sec-fetch-site': 'same-site' }, '{}')).status).toBe(403);
    expect(calls).toHaveLength(1);
  });

  it('spends the server token only for a signed-in Console session', async () => {
    const { calls, upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    const call = await compose(
      { TROGONAI_BOARD_UPSTREAM_URL: upstream.origin, TROGONAI_BOARD_DEV_TOKEN: 'dev-0123456789abcdef' },
      false,
    );
    expect((await call('POST', `/${boardServiceName}/ListBoards`, json, '{}')).status).toBe(401);
    expect((await call('GET', '/board/status')).status).toBe(401);
    expect(calls).toHaveLength(0);
  });

  it('reports a missing token and rejects a malformed one', async () => {
    const { upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    const call = await compose({ TROGONAI_BOARD_UPSTREAM_URL: upstream.origin });
    expect(JSON.parse((await call('GET', '/board/status')).text)).toEqual({
      state: 'credential-unavailable',
      credentials: 'none',
      terminal: false,
    });
    expect(() => localBoardGateway({ TROGONAI_BOARD_DEV_TOKEN: 'short' }, origin)).toThrow(/TROGONAI_BOARD_DEV_TOKEN/);
  });
});

describe('Board channel attachment and external delivery routes', () => {
  const files = '/board/v1alpha1/boards/brd-1/attachments';
  const sameOrigin = { origin, authorization: jwt };

  it('streams an upload to the Board attachment route with the file headers and the credential', async () => {
    const { calls, upstream } = await boardUpstreamServer(() => ({
      status: 201,
      body: '{"attachment":{"id":"att-1"}}',
      headers: { 'Set-Cookie': 'a=b' },
    }));
    const call = await consoleFor('trusted-proxy', upstream);
    const result = await call(
      'POST',
      files,
      {
        ...sameOrigin,
        'content-type': 'text/plain',
        'x-board-filename': 'release%20notes.txt',
        'trogonai-session': 'tag_1',
        cookie: 'session=secret',
      },
      'green release\n',
    );
    expect(result.status).toBe(201);
    expect(result.text).toBe('{"attachment":{"id":"att-1"}}');
    expect(result.headers['set-cookie']).toBeUndefined();
    expect(calls).toHaveLength(1);
    expect(calls[0].method).toBe('POST');
    expect(calls[0].url).toBe('/v1alpha1/boards/brd-1/attachments');
    expect(calls[0].body).toBe('green release\n');
    expect(calls[0].headers['content-type']).toBe('text/plain');
    expect(calls[0].headers['x-board-filename']).toBe('release%20notes.txt');
    expect(calls[0].headers.authorization).toBe(jwt);
    expect(calls[0].headers['board-session']).toBe('tag_1');
    expect(calls[0].headers.cookie).toBeUndefined();
    expect(calls[0].headers.origin).toBeUndefined();
  });

  it('refuses an upload over the Board attachment limit and never forwards more than the limit', async () => {
    let received = 0;
    let completed = 0;
    const port = await listen((req, res) => {
      req.on('error', () => {});
      req.on('data', (chunk: Buffer) => (received += chunk.length));
      req.on('end', () => {
        completed += 1;
        res.writeHead(201).end('{}');
      });
    });
    const call = await consoleFor('trusted-proxy', new URL(`http://127.0.0.1:${port}`));
    const declared = await call('POST', files, {
      ...sameOrigin,
      'content-type': 'application/octet-stream',
      'content-length': String(boardAttachmentLimit + 1),
    });
    expect(declared.status).toBe(413);
    expect(JSON.parse(declared.text)).toEqual({ code: 'too_large', message: 'attachments are at most 4 MB' });
    expect(received).toBe(0);
    const streamed = await call(
      'POST',
      files,
      { ...sameOrigin, 'content-type': 'application/octet-stream', 'transfer-encoding': 'chunked' },
      'a'.repeat(boardAttachmentLimit + 1),
    );
    expect(streamed.status).toBe(413);
    expect(received).toBeLessThanOrEqual(boardAttachmentLimit);
    expect(completed).toBe(0);
  });

  it('downloads through a Board GET and returns the file headers Board chose', async () => {
    const { calls, upstream } = await boardUpstreamServer(() => ({
      status: 200,
      body: 'green release\n',
      headers: {
        'Content-Type': 'text/plain',
        'Content-Disposition': "inline; filename*=UTF-8''release.txt",
        'Content-Security-Policy': "sandbox; default-src 'none'",
        'X-Content-Type-Options': 'nosniff',
        'Cache-Control': 'private, no-store',
        'Set-Cookie': 'a=b',
        Location: 'https://evil.example',
      },
    }));
    const call = await consoleFor('trusted-proxy', upstream);
    const result = await call('POST', `${files}/att-1`, sameOrigin, 'ignored');
    expect(result.status).toBe(200);
    expect(result.text).toBe('green release\n');
    expect(result.headers['content-type']).toBe('text/plain');
    expect(result.headers['content-disposition']).toBe("inline; filename*=UTF-8''release.txt");
    expect(result.headers['content-security-policy']).toBe("sandbox; default-src 'none'");
    expect(result.headers['x-content-type-options']).toBe('nosniff');
    expect(result.headers['set-cookie']).toBeUndefined();
    expect(result.headers.location).toBeUndefined();
    expect(calls).toHaveLength(1);
    expect(calls[0].method).toBe('GET');
    expect(calls[0].url).toBe('/v1alpha1/boards/brd-1/attachments/att-1');
    expect(calls[0].body).toBe('');
    expect(calls[0].headers.authorization).toBe(jwt);
  });

  it('reads the external delivery records of a thread through a Board GET', async () => {
    const records = '{"threadId":"t-1","origin":null,"messages":[]}';
    const { calls, upstream } = await boardUpstreamServer(() => ({
      status: 200,
      body: records,
      headers: { 'Cache-Control': 'private, no-store' },
    }));
    const call = await consoleFor('trusted-proxy', upstream);
    const result = await call('POST', '/board/v1alpha1/boards/brd-1/threads/t-1/external', sameOrigin);
    expect(result.status).toBe(200);
    expect(result.text).toBe(records);
    expect(result.headers['cache-control']).toBe('private, no-store');
    expect(calls[0].method).toBe('GET');
    expect(calls[0].url).toBe('/v1alpha1/boards/brd-1/threads/t-1/external');
    await call('POST', '/board/v1alpha1/boards/brd-1/threads/slack%3AC1/external', sameOrigin);
    expect(calls[1].url).toBe('/v1alpha1/boards/brd-1/threads/slack%3AC1/external');
  });

  it('attaches the signed-in persons token in direct sign-in mode', async () => {
    const { calls, upstream } = await boardUpstreamServer(() => ({ status: 200, body: 'bytes' }));
    const relay = credentialRelay(() => ({ status: 200, body: JSON.stringify({ token: idToken }) }));
    const call = await consoleFor('oidc', upstream, relay.listener);
    const result = await call('POST', `${files}/att-1`, { origin, cookie: consoleCookie });
    expect(result.status).toBe(200);
    expect(calls[0].headers.authorization).toBe(`Bearer ${idToken}`);
    expect(calls[0].headers.cookie).toBeUndefined();
  });

  it('answers 404, 405 or 403 for anything else without reaching Board', async () => {
    const { calls, upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    const call = await consoleFor('trusted-proxy', upstream);
    for (const path of [
      '/board/v1alpha1/boards/brd-1',
      '/board/v1alpha1/boards/brd-1/attachments/att-1/extra',
      '/board/v1alpha1/boards/brd-1/attachments/..',
      '/board/v1alpha1/boards/brd-1/attachments/%2e%2e',
      '/board/v1alpha1/boards/brd-1/attachments/att-1?x=1',
      '/board/v1alpha1/boards/brd-1/threads/t-1',
      '/board/v1alpha1/boards/brd-1/threads/t-1/messages',
      '/board/v1alpha1/boards/brd-1/issues/i-1/attachments/1/download',
      '/board/v1alpha1/boards//attachments',
      '/board/v1alpha1/boards/brd-1/attachments/a%2Fb',
      '/board/v1alpha1/boards/brd-1/attachments/%ZZ',
    ]) {
      expect((await call('POST', path, sameOrigin)).status, path).toBe(404);
    }
    expect((await call('GET', `${files}/att-1`, { authorization: jwt })).status).toBe(405);
    expect((await call('POST', `${files}/att-1`, { authorization: jwt })).status).toBe(403);
    expect((await call('POST', `${files}/att-1`, { origin: 'https://evil.example', authorization: jwt })).status).toBe(
      403,
    );
    expect(calls).toHaveLength(0);
  });
});
