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
import { connect, createServer as createHttp2Server } from 'node:http2';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { board } from '@trogonai/proto';
import { afterEach, beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';

import {
  boardAttachmentLimit,
  boardMethods,
  boardPaths,
  boardServiceName,
  boardUpstream,
  localBoardGateway,
  refusedBoardMethods,
} from './board-gateway';
import { providerConsole } from './provider-console';

const origin = 'https://localhost:8443';
const hostedOrigin = 'https://console.example';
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

// The relay of a trusted-proxy Console, whose verified bearer belongs to the session `current`. It answers like the
// provider gateway: 409 for a tag of another session, and the external session otherwise.
function proxyRelay(current: string) {
  const calls: { url?: string; headers: IncomingHttpHeaders }[] = [];
  const listener: RequestListener = (req, res) => {
    calls.push({ url: req.url, headers: req.headers });
    if (req.method !== 'GET' || req.url !== '/auth/session') return res.writeHead(500).end();
    const tag = req.headers['trogonai-session'];
    if (tag !== undefined && tag !== current) return res.writeHead(409, { 'TrogonAI-Session': 'mismatch' }).end();
    res.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify({ sessionTag: current }));
  };
  return { calls, listener };
}

async function consoleFor(
  mode: 'oidc' | 'direct-oidc' | 'trusted-proxy',
  upstream: URL | undefined,
  relay?: RequestListener,
) {
  // In trusted-proxy mode Board calls ask the relay only to check a session tag. Direct sign-in asks it for the token.
  const relayPort = await listen(
    relay ?? (mode === 'trusted-proxy' ? proxyRelay('tag_1').listener : (_req, res) => res.writeHead(500).end()),
  );
  return client(
    await listen(
      providerConsole({
        features: new Set(['provider-settings', 'board']),
        dist,
        origin: mode === 'direct-oidc' ? hostedOrigin : origin,
        relayPort,
        authMode: mode,
        boardUpstream: upstream,
      }),
    ),
  );
}

const post = { origin, 'content-type': 'application/json', 'connect-protocol-version': '1' };

describe('Board allowlist', () => {
  it('is the generated BoardService descriptor minus the methods refused to a browser session', () => {
    expect(board.BoardService.typeName).toBe(boardServiceName);
    const generated = board.BoardService.methods.map((method) => method.name).sort();
    expect([...refusedBoardMethods]).toEqual(['NarrowHandle']);
    expect([...boardMethods, ...refusedBoardMethods].sort()).toEqual(generated);
    expect(boardPaths.size).toBe(generated.length - refusedBoardMethods.length);
  });

  it('never issues a Board handle to a browser session, in any sign-in mode', async () => {
    const { calls, upstream } = await boardUpstreamServer(() => ({
      status: 200,
      body: '{"accessToken":"handle-for-the-page"}',
    }));
    const path = `/${boardServiceName}/NarrowHandle`;
    const relay = credentialRelay(() => ({ status: 200, body: JSON.stringify({ token: idToken }) }));
    const localOAuth = {
      handle: vi.fn<RequestListener>((_, res) => res.writeHead(500).end()),
      session: vi.fn(async () => ({ status: 204, seconds: '3600' }) as const),
    };
    const local = (env: NodeJS.ProcessEnv) =>
      providerConsole({
        features: new Set(['provider-settings', 'board']),
        dist,
        origin,
        localOAuth,
        gateway: '172.16.0.1',
        board: localBoardGateway({ TROGONAI_BOARD_UPSTREAM_URL: upstream.origin, ...env }, origin),
      });
    const consoles = {
      'trusted-proxy': await consoleFor('trusted-proxy', upstream),
      oidc: await consoleFor('oidc', upstream, relay.listener),
      'dev-token': client(await listen(local({ TROGONAI_BOARD_DEV_TOKEN: 'dev-0123456789abcdef' }))),
      'token-entry': client(await listen(local({ TROGONAI_BOARD_TOKEN_ENTRY: 'local-development' }))),
    };
    const saved = await consoles['token-entry']('POST', '/board/token', post, '{"token":"aaa.bbb.ccc"}');
    const pasted = String(saved.headers['set-cookie']?.[0]).split(';')[0];
    for (const [mode, call] of Object.entries(consoles)) {
      const cookie = mode === 'token-entry' ? pasted : consoleCookie;
      const result = await call('POST', path, { ...post, authorization: jwt, cookie }, '{}');
      expect(result.status, mode).toBe(404);
      expect(result.text, mode).not.toContain('handle-for-the-page');
    }
    expect(calls).toHaveLength(0);
  });
});

// Every browser speaks HTTP/2 to the Console once TLS negotiates it, and Node gives that request another shape.
describe('Board forwarding over HTTP/2', () => {
  async function http2Client(handler: ReturnType<typeof providerConsole>) {
    const server = createHttp2Server(handler).listen(0, '127.0.0.1');
    await once(server, 'listening');
    const address = server.address();
    if (!address || typeof address === 'string') throw new Error('Expected loopback');
    const peer = connect(`http://127.0.0.1:${address.port}`);
    onTestFinished(() => {
      peer.destroy();
      server.close();
    });
    return async (path: string, headers: Record<string, string | string[]>, body = '{}') => {
      const names = { ':method': 'POST', ':scheme': 'https', ':authority': new URL(origin).host, ':path': path };
      const call = peer.request({ ...names, ...post, ...headers });
      call.end(body);
      const [reply] = await once(call, 'response');
      let text = '';
      for await (const part of call) text += part;
      return { status: reply[':status'] as number, session: reply['trogonai-session'], text };
    };
  }

  it('forwards a page call and holds it to the same checks as over HTTP/1.1', async () => {
    const { calls, upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{"issues":[]}' }));
    const relayPort = await listen(proxyRelay('tag_1').listener);
    const call = await http2Client(
      providerConsole({
        features: new Set(['provider-settings', 'board']),
        dist,
        origin,
        relayPort,
        authMode: 'trusted-proxy',
        boardUpstream: upstream,
      }),
    );
    const signedIn = { authorization: jwt, 'trogonai-session': 'tag_1' };
    expect(await call(listMethod, signedIn, '{"boardId":"brd-1"}')).toMatchObject({
      status: 200,
      text: '{"issues":[]}',
    });
    expect(calls).toHaveLength(1);
    expect(calls[0].body).toBe('{"boardId":"brd-1"}');
    expect(calls[0].headers.authorization).toBe(jwt);
    expect(calls[0].headers['board-session']).toBe('tag_1');

    expect(await call(listMethod, { ...signedIn, 'trogonai-session': 'tag_0' })).toMatchObject({
      status: 409,
      session: 'mismatch',
    });
    for (const [changed, status] of [
      [{ origin: 'https://evil.example' }, 403],
      [{ origin: [origin, origin] }, 403],
      [{ 'sec-fetch-site': 'cross-site' }, 403],
      [{ ':authority': 'evil.example' }, 403],
      [{ host: 'evil.example' }, 403],
      [{ authorization: 'Bearer nope' }, 401],
    ] as const) {
      expect((await call(listMethod, { ...signedIn, ...(changed as object) })).status, JSON.stringify(changed)).toBe(
        status,
      );
    }
    expect(calls).toHaveLength(1);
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
      expect(result.headers['trogonai-session']).toBe('mismatch');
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
const consoleTag = createHash('sha256')
  .update(`trogonai.console.board-session.v1\0${consoleCookie}`)
  .digest('base64url');
const idToken = 'header.payload.signature';

// A token shaped like the one the relay verified. The Console only reads its claims to name the person and to stop
// sending it once it expires; Board verifies it on every call.
function signedToken(claims: Record<string, unknown>, expiresInSeconds = 3600) {
  const payload = {
    iss: 'https://idp.example',
    sub: 'person-1',
    exp: Math.floor(Date.now() / 1000) + expiresInSeconds,
    ...claims,
  };
  return `e30.${Buffer.from(JSON.stringify(payload)).toString('base64url')}.c2ln`;
}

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
  it.each(['oidc', 'direct-oidc'] as const)('Board uses the relay credential in %s', async (mode) => {
    const publicOrigin = mode === 'direct-oidc' ? hostedOrigin : origin;
    const { calls, upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{"issues":[]}' }));
    const relay = credentialRelay(() => ({ status: 200, body: JSON.stringify({ token: idToken }) }));
    const call = await consoleFor(mode, upstream, relay.listener);
    const result = await call(
      'POST',
      listMethod,
      {
        ...post,
        host: new URL(publicOrigin).host,
        origin: publicOrigin,
        authorization: 'Bearer forged.page.token',
        cookie: `other=1; ${consoleCookie}; __Host-trogon_connector_oauth=x`,
        'trogonai-session': consoleTag,
      },
      '{"boardId":"brd-1"}',
    );
    expect(result.status).toBe(200);
    expect(result.text).toBe('{"issues":[]}');
    expect(relay.calls).toHaveLength(1);
    expect(relay.calls[0].method).toBe('POST');
    expect(relay.calls[0].url).toBe('/internal/board-credential');
    expect(relay.calls[0].headers.origin).toBe(publicOrigin);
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

  it('never sends an expired token to Board and asks to sign in instead of failing', async () => {
    const { calls, upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    const relay = credentialRelay(() => ({ status: 200, body: JSON.stringify({ token: signedToken({}, -1) }) }));
    const call = await consoleFor('oidc', upstream, relay.listener);
    const result = await call('POST', listMethod, { ...post, cookie: consoleCookie });
    expect(result.status).toBe(401);
    expect(result.headers['trogonai-board-state']).toBe('sign-in-required');
    expect(calls).toHaveLength(0);
  });

  it('turns a Board refusal of the credential into a sign-in prompt', async () => {
    const { upstream } = await boardUpstreamServer(() => ({
      status: 401,
      body: '{"code":"unauthenticated","message":"credential verification failed"}',
    }));
    const relay = credentialRelay(() => ({ status: 200, body: JSON.stringify({ token: signedToken({}) }) }));
    const call = await consoleFor('oidc', upstream, relay.listener);
    const result = await call('POST', listMethod, { ...post, cookie: consoleCookie });
    expect(result.status).toBe(401);
    expect(result.headers['trogonai-board-state']).toBe('sign-in-required');
    expect(result.headers['set-cookie']).toBeUndefined();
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

describe('Board calls from a tab whose session was replaced', () => {
  const rest = '/board/v1alpha1/boards/brd-1';
  const routes = [
    ['a read', `/${boardServiceName}/ListIssues`],
    ['a write', `/${boardServiceName}/WriteMessage`],
    ['a stream', `/${boardServiceName}/Tail`],
    ['an attachment upload', `${rest}/attachments`],
    ['an attachment download', `${rest}/attachments/att-1`],
    ['the external delivery records', `${rest}/threads/t-1/external`],
    ['the live run check', `${rest}/threads/t-1/live-run`],
  ] as const;

  it.each(routes)('refuses %s with a stale tag behind a trusted proxy, before Board', async (_name, path) => {
    const { calls, upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    const relay = proxyRelay('tag_2');
    const call = await consoleFor('trusted-proxy', upstream, relay.listener);
    const headers = { ...post, authorization: jwt };
    const stale = await call('POST', path, { ...headers, 'trogonai-session': 'tag_1' }, '{}');
    expect(stale.status).toBe(409);
    expect(stale.headers['trogonai-session']).toBe('mismatch');
    expect(calls).toHaveLength(0);
    // The tag is checked against the exact bearer the call would spend.
    expect(relay.calls).toHaveLength(1);
    expect(relay.calls[0].headers.authorization).toBe(jwt);
    const current = await call('POST', path, { ...headers, 'trogonai-session': 'tag_2' }, '{}');
    expect(current.status).toBe(200);
    expect(calls).toHaveLength(1);
    expect(calls[0].headers['board-session']).toBe('tag_2');
  });

  it.each(routes)('refuses %s with a stale tag in direct sign-in, without releasing the token', async (_name, path) => {
    const { calls, upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    const relay = credentialRelay(() => ({ status: 200, body: JSON.stringify({ token: signedToken({}) }) }));
    const call = await consoleFor('oidc', upstream, relay.listener);
    const shown = JSON.parse((await call('GET', '/board/status', { cookie: consoleCookie })).text) as {
      sessionTag: string;
    };
    const replaced = '__Host-trogon_console=' + 'B'.repeat(43);
    relay.calls.length = 0;
    const headers = { ...post, 'trogonai-session': shown.sessionTag };
    const stale = await call('POST', path, { ...headers, cookie: replaced }, '{}');
    expect(stale.status).toBe(409);
    expect(stale.headers['trogonai-session']).toBe('mismatch');
    expect(relay.calls).toHaveLength(0);
    expect(calls).toHaveLength(0);
    expect((await call('POST', path, { ...headers, cookie: consoleCookie }, '{}')).status).toBe(200);
    expect(calls).toHaveLength(1);
    expect(calls[0].headers['trogonai-session']).toBeUndefined();
  });

  it('names a direct sign-in the same way to Board, the Console session and sign-out', async () => {
    const { upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    const call = await consoleFor('oidc', upstream, (req, res) => {
      if (req.url === '/internal/board-credential')
        return res
          .writeHead(200, { 'Content-Type': 'application/json' })
          .end(JSON.stringify({ token: signedToken({}) }));
      res.writeHead(204, req.url === '/auth/session' ? { 'x-trogonai-session-seconds': '300' } : {}).end();
    });
    const { sessionTag } = JSON.parse((await call('GET', '/board/status', { cookie: consoleCookie })).text);
    const session = await call('POST', '/auth/session', { origin, cookie: consoleCookie });
    expect(session.headers['trogonai-session']).toBe(sessionTag);
    const signOut = { origin, 'trogonai-session': sessionTag };
    const replaced = '__Host-trogon_console=' + 'B'.repeat(43);
    expect(await call('POST', '/auth/logout', { ...signOut, cookie: replaced })).toMatchObject({
      status: 409,
      headers: { 'trogonai-session': 'mismatch' },
    });
    expect((await call('POST', '/auth/logout', { ...signOut, cookie: consoleCookie })).status).toBe(204);
  });

  it('asks to sign in when the relay no longer accepts the bearer, and never guesses when it cannot answer', async () => {
    const { calls, upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    for (const [relayStatus, status, state] of [
      [401, 401, 'sign-in-required'],
      [403, 401, 'sign-in-required'],
      [500, 502, 'unavailable'],
      [409, 502, 'unavailable'],
      [200, 502, 'unavailable'],
    ] as const) {
      const call = await consoleFor('trusted-proxy', upstream, (_req, res) => res.writeHead(relayStatus).end());
      const result = await call('POST', listMethod, { ...post, authorization: jwt, 'trogonai-session': 'tag_1' });
      expect(result.status, String(relayStatus)).toBe(status);
      expect(result.headers['trogonai-board-state']).toBe(state);
    }
    expect(calls).toHaveLength(0);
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

  it('reports who Board will see in direct sign-in mode, the same way Board names the person', async () => {
    const { upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    const token = signedToken({ preferred_username: 'ada', email: 'ada@example.com' });
    const relay = credentialRelay(() => ({ status: 200, body: JSON.stringify({ token }) }));
    const call = await consoleFor('oidc', upstream, relay.listener);
    const status = await call('GET', '/board/status', { cookie: consoleCookie });
    expect(status.status).toBe(200);
    expect(JSON.parse(status.text)).toEqual({
      state: 'ready',
      credentials: 'session',
      terminal: false,
      identity: { issuer: 'https://idp.example', subject: 'person-1', displayName: 'ada' },
      sessionTag: consoleTag,
    });
    expect(status.text).not.toContain(token);
    expect(status.text).not.toContain('A'.repeat(43));
  });

  it('asks to sign in, in direct sign-in mode, without a live or unexpired sign-in', async () => {
    const { upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    for (const [answer, cookie] of [
      [{ status: 200, body: JSON.stringify({ token: signedToken({}) }) }, undefined],
      [{ status: 401 }, consoleCookie],
      [{ status: 200, body: JSON.stringify({ token: signedToken({}, -60) }) }, consoleCookie],
    ] as const) {
      const relay = credentialRelay(() => answer);
      const call = await consoleFor('oidc', upstream, relay.listener);
      const status = await call('GET', '/board/status', cookie === undefined ? {} : { cookie });
      expect(JSON.parse(status.text)).toEqual({
        state: 'sign-in-required',
        credentials: 'session',
        terminal: false,
      });
    }
  });

  it('reports the sign-in service as unavailable when the relay cannot answer', async () => {
    const { upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    const relay = credentialRelay(() => ({ status: 500 }));
    const call = await consoleFor('oidc', upstream, relay.listener);
    const status = await call('GET', '/board/status', { cookie: consoleCookie });
    expect(status.status).toBe(502);
    expect(status.headers['trogonai-board-state']).toBe('unavailable');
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

describe('Board channel attachment, external delivery and live run routes', () => {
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

  it('asks Board to check the worker of a thread through a Board GET', async () => {
    const answer = '{"verified":false,"reason":"unavailable"}';
    const { calls, upstream } = await boardUpstreamServer(() => ({
      status: 200,
      body: answer,
      headers: { 'Cache-Control': 'private, no-store', 'Set-Cookie': 'a=b' },
    }));
    const call = await consoleFor('trusted-proxy', upstream);
    const path = '/board/v1alpha1/boards/brd-1/threads/t-1/live-run';
    const result = await call('POST', path, { ...sameOrigin, 'trogonai-session': 'tag_1' });
    expect(result.status).toBe(200);
    expect(result.text).toBe(answer);
    expect(result.headers['cache-control']).toBe('private, no-store');
    expect(result.headers['set-cookie']).toBeUndefined();
    expect(calls).toHaveLength(1);
    expect(calls[0].method).toBe('GET');
    expect(calls[0].url).toBe('/v1alpha1/boards/brd-1/threads/t-1/live-run');
    expect(calls[0].headers.authorization).toBe(jwt);
    expect(calls[0].headers['board-session']).toBe('tag_1');
    expect((await call('GET', path, { authorization: jwt })).status).toBe(405);
    expect((await call('POST', path, { origin })).status).toBe(401);
    expect((await call('POST', path, { origin: 'https://evil.example', authorization: jwt })).status).toBe(403);
    expect(calls).toHaveLength(1);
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

  it('refuses an anonymous attachment download without reaching Board', async () => {
    const { calls, upstream } = await boardUpstreamServer(() => ({ status: 200, body: 'green release' }));
    for (const mode of ['trusted-proxy', 'oidc'] as const) {
      const call = await consoleFor(mode, upstream);
      const result = await call('POST', `${files}/att-1`, { origin });
      expect(result.status, mode).toBe(401);
      expect(result.headers['trogonai-board-state'], mode).toBe('sign-in-required');
      expect(JSON.parse(result.text), mode).toEqual({ code: 'unauthenticated', message: 'Sign in to use Board.' });
    }
    expect(calls).toHaveLength(0);
  });

  it('asks Board on every attachment download and relays the denial once access is revoked', async () => {
    let revoked = false;
    const { calls, upstream } = await boardUpstreamServer(() =>
      revoked
        ? { status: 404, body: '{"code":"not_found","message":"attachment not found"}' }
        : { status: 200, body: 'green release', headers: { 'Content-Type': 'text/plain' } },
    );
    const call = await consoleFor('trusted-proxy', upstream);
    expect((await call('POST', `${files}/att-1`, sameOrigin)).text).toBe('green release');
    revoked = true;
    const denied = await call('POST', `${files}/att-1`, sameOrigin);
    expect(denied.status).toBe(404);
    expect(denied.text).toBe('{"code":"not_found","message":"attachment not found"}');
    expect(calls).toHaveLength(2);
  });

  it('stops attachment downloads once the direct sign-in session is revoked', async () => {
    let revoked = false;
    const { calls, upstream } = await boardUpstreamServer(() => ({ status: 200, body: 'green release' }));
    const relay = credentialRelay(() =>
      revoked ? { status: 401 } : { status: 200, body: JSON.stringify({ token: idToken }) },
    );
    const call = await consoleFor('oidc', upstream, relay.listener);
    const signedIn = { origin, cookie: consoleCookie };
    expect((await call('POST', `${files}/att-1`, signedIn)).status).toBe(200);
    revoked = true;
    const denied = await call('POST', `${files}/att-1`, signedIn);
    expect(denied.status).toBe(401);
    expect(denied.headers['trogonai-board-state']).toBe('sign-in-required');
    expect(denied.text).not.toContain('green release');
    expect(calls).toHaveLength(1);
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
      '/board/v1alpha1/boards/brd-1/threads/t-1/live-run/extra',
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

describe('local token entry', () => {
  async function entry(upstream: URL) {
    const localOAuth = {
      handle: vi.fn<RequestListener>((_, res) => res.writeHead(500).end()),
      session: vi.fn(async () => ({ status: 204, seconds: '3600' }) as const),
    };
    const board = localBoardGateway(
      { TROGONAI_BOARD_UPSTREAM_URL: upstream.origin, TROGONAI_BOARD_TOKEN_ENTRY: 'local-development' },
      origin,
    );
    const send = client(await listen(providerConsole({ dist, origin, localOAuth, gateway: '172.16.0.1', board })));
    return { send, page: { origin, 'content-type': 'application/json' } };
  }

  it('asks for a token, keeps it on the server behind an HttpOnly cookie, and attaches it', async () => {
    const { calls, upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{"boards":[]}' }));
    const { send, page } = await entry(upstream);
    const list = `/${boardServiceName}/ListBoards`;
    expect(JSON.parse((await send('GET', '/board/status')).text)).toEqual({
      state: 'token-required',
      credentials: 'token-entry',
      terminal: false,
    });
    const refused = await send('POST', list, page, '{}');
    expect(refused.status).toBe(401);
    expect(refused.headers['trogonai-board-state']).toBe('token-required');

    const saved = await send('POST', '/board/token', page, JSON.stringify({ token: ' aaa.bbb.ccc ' }));
    expect(saved.status).toBe(204);
    const setCookie = String(saved.headers['set-cookie']?.[0]);
    expect(setCookie).toMatch(/^trogon_board_token=[A-Za-z0-9_-]{43}; Path=\/; HttpOnly; SameSite=Strict$/);
    expect(setCookie).not.toContain('aaa.bbb.ccc');
    const cookie = setCookie.split(';')[0];

    expect(JSON.parse((await send('GET', '/board/status', { cookie })).text)).toEqual({
      state: 'ready',
      credentials: 'token-entry',
      terminal: true,
    });
    expect(
      (await send('POST', list, { ...page, cookie, authorization: 'Bearer page.minted.token' }, '{}')).status,
    ).toBe(200);
    expect(calls).toHaveLength(1);
    expect(calls[0].headers.authorization).toBe('Bearer aaa.bbb.ccc');
    expect(calls[0].headers.cookie).toBeUndefined();

    const forgotten = await send('DELETE', '/board/token', { origin: page.origin, cookie });
    expect(forgotten.status).toBe(204);
    expect(String(forgotten.headers['set-cookie']?.[0])).toContain('Max-Age=0');
    expect(JSON.parse((await send('GET', '/board/status', { cookie })).text).state).toBe('token-required');
  });

  it('refuses a token that is not a JWT, or one sent from another origin', async () => {
    const { upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    const { send, page } = await entry(upstream);
    for (const body of ['{"token":"not a jwt"}', '{}', 'nope']) {
      expect((await send('POST', '/board/token', page, body)).status).toBe(400);
    }
    const foreign = { ...page, origin: 'http://evil.example' };
    expect((await send('POST', '/board/token', foreign, '{"token":"aaa.bbb.ccc"}')).status).toBe(403);
    expect((await send('GET', '/board/token', page)).status).toBe(405);
  });

  it('drops a pasted token Board refuses and asks for a new one', async () => {
    const { upstream } = await boardUpstreamServer(() => ({ status: 401, body: '{"code":"unauthenticated"}' }));
    const { send, page } = await entry(upstream);
    const saved = await send('POST', '/board/token', page, '{"token":"aaa.bbb.ccc"}');
    const cookie = String(saved.headers['set-cookie']?.[0]).split(';')[0];
    const result = await send('POST', `/${boardServiceName}/ListBoards`, { ...page, cookie }, '{}');
    expect(result.status).toBe(401);
    expect(result.headers['trogonai-board-state']).toBe('token-required');
    expect(String(result.headers['set-cookie']?.[0])).toContain('Max-Age=0');
    expect(JSON.parse((await send('GET', '/board/status', { cookie })).text).state).toBe('token-required');
  });

  it('is only for local development, and never alongside a static token', () => {
    expect(() => localBoardGateway({ TROGONAI_BOARD_TOKEN_ENTRY: 'on' }, origin)).toThrow(/TROGONAI_BOARD_TOKEN_ENTRY/);
    expect(() =>
      localBoardGateway(
        { TROGONAI_BOARD_TOKEN_ENTRY: 'local-development', TROGONAI_BOARD_DEV_TOKEN: 'dev-0123456789abcdef' },
        origin,
      ),
    ).toThrow(/not both/);
  });

  it('is not served by the deployed Console', async () => {
    const { upstream } = await boardUpstreamServer(() => ({ status: 200, body: '{}' }));
    for (const mode of ['oidc', 'trusted-proxy'] as const) {
      const call = await consoleFor(mode, upstream);
      expect((await call('POST', '/board/token', post, '{"token":"aaa.bbb.ccc"}')).status).toBe(404);
    }
  });
});
