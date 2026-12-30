import { once } from 'node:events';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, request, type OutgoingHttpHeaders, type RequestListener } from 'node:http';
import { connect, createServer as createHttp2Server } from 'node:http2';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { Code } from '@connectrpc/connect';
import {
  teamChannel,
  teamCollaboration,
  teamInput,
  teamJob,
  teamRole,
  teams,
  teamWork,
  workflowManagement,
} from '@trogonai/proto';
import { afterEach, beforeEach, expect, it, onTestFinished, vi } from 'vitest';

import { sessionInputClient } from '@/features/teams/session-input-client';

import { withConsoleHealth, type ConsoleResponse } from './console-http';
import { dashboardRedirect } from './dashboard-redirect';
import {
  getTeamPath,
  teamChannelPaths,
  teamChannelService,
  teamCollaborationPaths,
  teamCollaborationService,
  teamInputPaths,
  teamInputService,
  teamJobPaths,
  teamJobService,
  teamDelegationPaths,
  teamDelegationService,
  teamMembershipPaths,
  teamRolePaths,
  teamRoleService,
  teamWorkPaths,
  teamWorkService,
  workflowPaths,
  upstreamPort,
  workflowService,
} from './hosted-rpc';
import { matchesProviderPage, providerConsole } from './provider-console';

const origin = 'https://localhost:8443';
const features = new Set(['provider-settings'] as const);
const servers = new Set<ReturnType<typeof createServer>>();
let dist: string;

beforeEach(() => {
  dist = mkdtempSync(join(tmpdir(), 'console-test-'));
  mkdirSync(join(dist, 'assets'));
  writeFileSync(join(dist, 'index.html'), '<head></head><main>Settings</main>');
  writeFileSync(join(dist, 'assets', 'index-test.js'), 'export {}');
  writeFileSync(join(dist, 'assets', 'demo-test.js'), 'export {}');
  writeFileSync(join(dist, 'assets', 'settings-test.js'), 'export {}');
  writeFileSync(join(dist, 'assets', 'board-console-test.js'), 'export {}');
  writeFileSync(join(dist, 'assets', 'workflows-test.js'), 'export {}');
  writeFileSync(join(dist, 'assets', 'team-roster.js'), 'export {}');
  mkdirSync(join(dist, '.vite'));
  writeFileSync(
    join(dist, '.vite', 'manifest.json'),
    JSON.stringify({
      'index.html': { file: 'assets/index-test.js' },
      'src/features/provider-settings/provider-settings.tsx': { file: 'assets/settings-test.js' },
      'src/routes/workflows.tsx?tsr-split=component': { file: 'assets/workflows-test.js' },
      'src/features/teams/team-roster.tsx': { file: 'assets/team-roster.js' },
      'src/board-console.tsx': { file: 'assets/board-console-test.js' },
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

async function fixture(relay: RequestListener) {
  return consoleClient(await listen(relay));
}

async function consoleClient(relayPort: number, authMode: 'oidc' | 'trusted-proxy' = 'oidc', publicOrigin = origin) {
  const port = await listen(providerConsole({ features, dist, origin: publicOrigin, relayPort, authMode }));
  return client(port, publicOrigin);
}

function client(port: number, publicOrigin: string) {
  return async (method: string, path: string, headers: OutgoingHttpHeaders = {}, body: string | Uint8Array = '') => {
    const req = request({
      host: '127.0.0.1',
      port,
      method,
      path,
      headers: { host: new URL(publicOrigin).host, ...headers },
    });
    req.end(body);
    const [reply] = await once(req, 'response');
    const parts: Buffer[] = [];
    for await (const part of reply) parts.push(part);
    const bytes = Buffer.concat(parts);
    return { status: reply.statusCode, headers: reply.headers, text: bytes.toString(), bytes };
  };
}

it.each(['oidc', 'trusted-proxy'] as const)('answers health probes before host and %s checks', async (mode) => {
  const relay = vi.fn<RequestListener>((_, res) => res.writeHead(500).end());
  const call = await consoleClient(await listen(relay), mode);
  for (const path of ['/-/liveness', '/-/readiness']) {
    for (const method of ['GET', 'HEAD']) {
      const reply = await call(method, path, { host: 'probe.invalid' });
      expect(reply).toMatchObject({ status: 200, text: '', headers: { 'cache-control': 'no-store' } });
      expect(reply.headers.location).toBeUndefined();
      expect(reply.headers['set-cookie']).toBeUndefined();
    }
    expect(await call('POST', path)).toMatchObject({ status: 405, text: '' });
  }
  expect((await call('GET', '/healthz')).status).toBe(404);
  for (const path of ['/-/startup', '/-/liveness/details', '/-/metrics', '/grpc.health.v1.Health/Check']) {
    expect((await call('GET', path, { host: 'probe.invalid' })).status).toBe(404);
  }
  expect(relay).not.toHaveBeenCalled();
});

it('withdraws readiness before in-flight responses close and keeps liveness available until then', async () => {
  let started: (response: ConsoleResponse) => void;
  const active = new Promise<ConsoleResponse>((resolve) => {
    started = resolve;
  });
  const handler = withConsoleHealth((_, res) => started(res));
  const call = client(await listen(handler), origin);
  const pending = call('GET', '/app');
  const response = await active;
  const close = vi.fn();
  handler.drain(close);
  handler.drain(close);
  expect(await call('GET', '/-/readiness')).toMatchObject({ status: 503, text: '' });
  expect(await call('GET', '/-/liveness')).toMatchObject({ status: 200, text: '' });
  expect(await call('GET', '/app')).toMatchObject({ status: 503, text: '' });
  expect(close).not.toHaveBeenCalled();
  response.writeHead(200).end('finished');
  expect(await pending).toMatchObject({ status: 200, text: 'finished' });
  expect(close).toHaveBeenCalledOnce();
});

it('keeps host, origin and session checks on HTTP/2 while probes bypass the relay', async () => {
  const seen = vi.fn();
  const relayPort = await listen((req, res) => {
    seen(req.headers.cookie);
    res.writeHead(204, { 'x-trogonai-session-seconds': '123' }).end();
  });
  const server = createHttp2Server(providerConsole({ features, dist, origin, relayPort })).listen(0, '127.0.0.1');
  await once(server, 'listening');
  const address = server.address();
  if (!address || typeof address === 'string') throw new Error('Expected loopback');
  const peer = connect('http://127.0.0.1:' + address.port);
  onTestFinished(() => {
    peer.destroy();
    server.close();
  });
  const call = async (path: string, headers: Record<string, string | string[] | undefined> = {}, body?: string) => {
    const req = peer.request({ ':scheme': 'https', ':authority': 'localhost:8443', ':path': path, ...headers });
    if (body) req.write(body);
    req.end();
    const [reply] = await once(req, 'response');
    let text = '';
    for await (const chunk of req) text += chunk;
    return { status: reply[':status'], text };
  };
  for (const path of ['/-/liveness', '/-/readiness']) {
    expect(await call(path, { ':authority': 'probe.invalid' })).toEqual({ status: 200, text: '' });
  }
  const path = '/auth/session';
  const cookie = '__Host-trogon_console=' + 's'.repeat(43);
  const post = { ':method': 'POST', origin, cookie };
  for (const changed of [
    { ':scheme': 'http' },
    { ':authority': 'other.test' },
    { host: 'other.test' },
    { origin: [origin, origin] },
  ])
    expect((await call(path, { ...post, ...changed })).status).toBe(403);
  expect((await call(path, post, 'unexpected')).status).toBe(400);
  expect((await call(path, { ...post, cookie: [cookie, cookie] })).status).toBe(401);
  expect(seen).not.toHaveBeenCalled();
  expect((await call(path, { ...post, cookie: ['other=1', cookie] })).status).toBe(204);
  expect(seen).toHaveBeenCalledExactlyOnceWith(cookie);
});

it('requires a live relay session for settings code, forwarding only the Console cookie', async () => {
  const session = '__Host-trogon_console=' + 's'.repeat(43);
  let active = true;
  const seen = vi.fn();
  const call = await fixture((req, res) => {
    seen(req.method, req.url, req.headers.origin, req.headers.cookie);
    if (!active) return res.writeHead(401).end('private');
    res.writeHead(204, { 'x-trogonai-session-seconds': '123' }).end();
  });
  const cookie = session + '; other=1';
  const script = '/assets/settings-test.js';
  expect((await call('GET', script)).status).toBe(401);
  expect((await call('POST', '/auth/session', { cookie })).status).toBe(403);
  expect((await call('POST', '/auth/session', { cookie, origin }, 'other=1')).status).toBe(400);
  expect(seen).not.toHaveBeenCalled();
  expect(await call('POST', '/auth/session', { origin, cookie })).toMatchObject({
    status: 204,
    headers: { 'x-trogonai-session-seconds': '123' },
  });
  expect((await call('GET', script, { cookie })).status).toBe(200);
  expect((await call('GET', '/assets/demo-test.js', { cookie })).status).toBe(404);
  active = false;
  expect(await call('GET', script, { cookie })).toMatchObject({ status: 401, text: '' });
  expect(seen).toHaveBeenCalledTimes(3);
  for (const args of seen.mock.calls) expect(args).toEqual(['POST', '/auth/session', origin, session]);
});

it('binds direct sign-out to the session the page names, without exposing the cookie', async () => {
  const shown = '__Host-trogon_console=' + 's'.repeat(43);
  const newer = '__Host-trogon_console=' + 'n'.repeat(43);
  const loggedOut = vi.fn();
  const call = await fixture((req, res) => {
    if (req.url === '/auth/session') return res.writeHead(204, { 'x-trogonai-session-seconds': '123' }).end();
    loggedOut(req.headers.cookie, req.headers['trogonai-session']);
    res.writeHead(204, { 'set-cookie': '__Host-trogon_console=; Path=/; Secure; HttpOnly; Max-Age=0' }).end();
  });
  const tagOf = async (cookie: string) =>
    (await call('POST', '/auth/session', { origin, cookie })).headers['trogonai-session'];
  const tag = await tagOf(shown);
  expect(tag).toMatch(/^[A-Za-z0-9_-]{43}$/);
  expect(tag).not.toContain('sss');
  expect(await tagOf(shown)).toBe(tag);
  expect(await tagOf(newer)).not.toBe(tag);

  const signOut = (cookie: string | undefined, named: string | string[]) =>
    call('POST', '/auth/logout', { origin, ...(cookie && { cookie }), 'trogonai-session': named });
  for (const stale of [await signOut(newer, tag), await signOut(shown, 'forged'), await signOut(shown, [tag, tag])]) {
    expect(stale).toMatchObject({ status: 409, headers: { 'trogonai-session': 'mismatch' }, text: '' });
    expect(stale.headers['set-cookie']).toBeUndefined();
  }
  expect(loggedOut).not.toHaveBeenCalled();

  // The reply can arrive after another tab signed in, so it must not clear the cookie that tab now holds.
  const ended = await signOut(shown, tag);
  expect(ended.status).toBe(204);
  expect(ended.headers['set-cookie']).toBeUndefined();
  for (const cookie of [undefined, 'other=1']) expect((await signOut(cookie, tag)).status).toBe(204);
  expect(loggedOut.mock.calls).toEqual([
    [shown, undefined],
    [undefined, undefined],
    [undefined, undefined],
  ]);
});

it('serves only Provider Settings and production assets on the configured host', async () => {
  const relay = vi.fn();
  const call = await fixture(relay);
  for (const path of ['/provider-settings?view=personal', '/provider-settings/']) {
    const result = await call('GET', path);
    expect(result.status).toBe(200);
    expect(result.headers['referrer-policy']).toBe('same-origin');
    expect(result.text).toContain('<main>Settings</main>');
    expect(matchesProviderPage(result.text, 'relay')).toBe(true);
    expect(matchesProviderPage(result.text, 'local')).toBe(false);
    expect(result.text).not.toContain('trogonai-worker-access');
  }
  expect((await call('GET', '/assets/index-test.js')).headers['content-type']).toBe('text/javascript');
  expect((await call('GET', '/provider-settings', { host: 'other.example' })).status).toBe(403);
  for (const path of [
    '/',
    '/providers',
    '/index.html',
    '/assets/demo-test.js',
    '/assets/../index.html',
    '/@vite/client',
    '/boards',
    '/boards/brd-1/issues',
  ]) {
    expect((await call('GET', path)).status).toBe(404);
  }
  expect(relay).not.toHaveBeenCalled();
});

it('serves Board pages from a relay with a Board upstream and keeps their code behind the session', async () => {
  writeFileSync(join(dist, 'assets', 'board-entry-test.js'), 'export {}');
  writeFileSync(join(dist, 'assets', 'board-test.js'), 'export {}');
  writeFileSync(join(dist, 'assets', 'providers-test.js'), 'export {}');
  writeFileSync(join(dist, 'assets', 'board-shared-test.js'), 'export {}');
  writeFileSync(
    join(dist, '.vite', 'manifest.json'),
    JSON.stringify({
      'index.html': { file: 'assets/index-test.js' },
      'src/features/provider-settings/provider-settings.tsx': { file: 'assets/settings-test.js' },
      'src/demo.tsx': { file: 'assets/demo-test.js' },
      'src/features/teams/team-roster.tsx': { file: 'assets/team-roster.js' },
      'src/board-console.tsx': {
        file: 'assets/board-entry-test.js',
        dynamicImports: ['src/routes/boards.$boardId.tsx?tsr-split=component', 'src/routes/providers.index.tsx'],
      },
      'src/routes/boards.$boardId.tsx?tsr-split=component': {
        file: 'assets/board-test.js',
        imports: ['_board-shared-test.js'],
      },
      '_board-shared-test.js': { file: 'assets/board-shared-test.js' },
      'src/routes/providers.index.tsx': { file: 'assets/providers-test.js' },
    }),
  );
  let active = false;
  const relayPort = await listen((_req, res) => {
    if (!active) return res.writeHead(401).end();
    res.writeHead(204, { 'x-trogonai-session-seconds': '123' }).end();
  });
  const port = await listen(
    providerConsole({
      features: new Set(['provider-settings', 'board']),
      dist,
      origin,
      relayPort,
      authMode: 'oidc',
      boardUpstream: new URL('http://127.0.0.1:1'),
    }),
  );
  const call = client(port, origin);
  const cookie = '__Host-trogon_console=' + 's'.repeat(43);
  for (const path of [
    '/boards',
    '/boards/',
    '/boards/brd-1',
    '/boards/brd-1/inbox',
    '/boards/brd-1/issues/ISS-1?x=1',
    '/board?board=brd-1&issue=ISS-1',
  ]) {
    for (const method of ['GET', 'HEAD']) {
      const result = await call(method, path);
      expect(result.status).toBe(200);
      expect(result.headers['content-type']).toBe('text/html; charset=utf-8');
      expect(result.headers['cache-control']).toBe('no-store');
      if (method === 'GET') expect(matchesProviderPage(result.text, 'relay')).toBe(true);
    }
  }
  for (const path of ['/boards/brd-1/unknown', '/boards/brd-1/inbox/1', '/boards/brd-1/issues/1/2', '/providers']) {
    expect((await call('GET', path)).status).toBe(404);
  }
  expect((await call('POST', '/boards/brd-1', { origin })).status).toBe(404);
  expect((await call('GET', '/boards', { host: 'other.example' })).status).toBe(403);
  // A chunk a Board route imports statically is served with it.
  const boardScripts = ['/assets/board-entry-test.js', '/assets/board-test.js', '/assets/board-shared-test.js'];
  for (const script of boardScripts) {
    expect((await call('GET', script, { cookie })).status).toBe(401);
  }
  active = true;
  for (const script of boardScripts) {
    expect((await call('GET', script, { cookie })).status).toBe(200);
  }
  expect((await call('GET', '/assets/demo-test.js', { cookie })).status).toBe(404);
  expect((await call('GET', '/assets/providers-test.js', { cookie })).status).toBe(404);
});

it('preserves callback queries and separate cookies without following login or provider redirects', async () => {
  const seen = vi.fn();
  const call = await fixture((req, res) => {
    seen(req.method, req.url, req.headers.origin, req.headers.cookie, req.headers.authorization);
    res
      .writeHead(303, {
        Location: '/provider-settings',
        'Set-Cookie': ['lang=en; Secure', 'theme=dark; Secure'],
        'Access-Control-Allow-Origin': '*',
      })
      .end();
  });
  const login = await call('POST', '/auth/login', { origin, cookie: 'lang=en', authorization: 'unused' });
  expect(login.status).toBe(303);
  expect(login.headers.location).toBe('/provider-settings');
  expect(login.headers['set-cookie']).toEqual(['lang=en; Secure', 'theme=dark; Secure']);
  expect(login.headers['cache-control']).toBe('no-store');
  expect(login.headers['referrer-policy']).toBe('no-referrer');
  expect(login.headers['access-control-allow-origin']).toBeUndefined();
  expect(seen).toHaveBeenCalledExactlyOnceWith('POST', '/auth/login', origin, undefined, undefined);
  for (const path of ['/auth/callback?error=access_denied', '/auth/provider/callback?error=access_denied&test=a%2Bb']) {
    expect((await call('GET', path, { cookie: 'lang=en' })).status).toBe(303);
    expect(seen).toHaveBeenLastCalledWith('GET', path, undefined, undefined, undefined);
  }
});

it('requests the public provider origin from the signed-in status endpoint', async () => {
  const call = await fixture((req, res) => {
    res.writeHead(req.headers.accept === 'application/json' ? 200 : 406).end();
  });
  expect((await call('POST', '/auth/provider/status', { origin, accept: 'application/json' })).status).toBe(200);
});

it('forwards the well-known authentication configuration without forwarding browser credentials', async () => {
  const seen = vi.fn();
  const call = await fixture((req, res) => {
    seen(req.method, req.url, req.headers.origin, req.headers.cookie, req.headers.authorization);
    res.writeHead(200, { 'Content-Type': 'application/json' }).end('{"kind":"DashboardAuthentication"}');
  });
  for (const path of ['/.well-known/trogonai-authentication', '/auth/config']) {
    for (const target of [path, path + '?source=console']) {
      const reply = await call('GET', target, { cookie: 'session=private', authorization: 'unused' });
      expect(reply.status).toBe(200);
      expect(reply.text).toBe('{"kind":"DashboardAuthentication"}');
      expect(reply.headers['content-type']).toBe('application/json');
      expect(reply.headers['cache-control']).toBe('no-store');
      expect(seen).toHaveBeenLastCalledWith('GET', target, undefined, undefined, undefined);
    }
  }
});

it('preserves manual callback completion, account forms and Connect request bodies', async () => {
  const seen = vi.fn();
  const call = await fixture(async (req, res) => {
    let body = '';
    for await (const chunk of req) body += chunk;
    seen(req.url, req.headers['content-type'], body, req.headers['connect-protocol-version']);
    res.writeHead(204, { Location: '/provider-settings?oauth=returned' }).end();
  });
  const callback = '/auth/provider/callback';
  const address = origin + callback + '?error=access_denied';
  const reply = await call('POST', callback, { origin, 'content-type': 'text/plain' }, address);
  expect(reply.status).toBe(204);
  expect(reply.headers.location).toBe('/provider-settings?oauth=returned');
  expect(seen).toHaveBeenLastCalledWith(callback, 'text/plain', address, undefined);
  for (const action of ['connect', 'reconnect', 'status', 'disconnect', 'test']) {
    const path = '/auth/provider/' + action;
    const type = 'application/x-www-form-urlencoded';
    expect((await call('POST', path, { origin, 'content-type': type }, 'slot=work')).status).toBe(204);
    expect(seen).toHaveBeenLastCalledWith(path, type, 'slot=work', undefined);
  }
  const rpc = '/trogonai.model_access.provider_management.v1alpha1.ProviderSessionService/RunSessionTurn';
  const headers = { origin, 'content-type': 'application/proto', 'connect-protocol-version': '1' };
  expect((await call('POST', rpc, headers, 'message')).status).toBe(204);
  expect(seen).toHaveBeenLastCalledWith(rpc, 'application/proto', 'message', '1');
});

it('keeps invalid requests out of the relay', async () => {
  const relay = vi.fn((_req, res) => res.writeHead(200).end());
  const call = await fixture(relay);
  for (const headers of [
    {},
    { origin: 'https://other.test' },
    { Origin: [origin, origin] },
    { origin, host: 'localhost:8444' },
  ]) {
    expect((await call('POST', '/auth/login', headers)).status).toBe(403);
  }
  expect((await call('POST', '/auth/login', { origin, 'Content-Type': ['text/plain', 'text/plain'] })).status).toBe(
    400,
  );
  expect((await call('GET', '/auth/provider/connect')).status).toBe(404);
  for (const path of [
    '/internal/provider-ready',
    '/auth/callback',
    '/auth/provider/callback?query',
    '/auth/provider/other',
    '/unknown.Service/Test',
  ]) {
    expect((await call('POST', path, { origin })).status).toBe(404);
  }
  expect(relay).not.toHaveBeenCalled();
});

it('returns a neutral error without retrying when the relay drops a mutation', async () => {
  const relay = vi.fn((_req, res) => res.destroy());
  const call = await fixture(relay);
  const reply = await call('POST', '/auth/provider/connect', { origin });
  expect(reply.status).toBe(502);
  expect(reply.text).toBe('');
  expect(relay).toHaveBeenCalledOnce();
});

it('requires a canonical HTTPS loopback origin and a distinct relay port', () => {
  for (const url of ['http://localhost:8443', 'https://other.test', origin + '/path', origin + '/']) {
    expect(() => providerConsole({ features, dist, origin: url, relayPort: 8081 })).toThrow();
  }
  for (const relayPort of [0, 8443, 65536, 2.5]) {
    expect(() => providerConsole({ features, dist, origin, relayPort })).toThrow();
  }
});

it('requires a single explicit backend for the server, page and Chrome launcher', () => {
  const localOAuth = { handle: vi.fn(), session: vi.fn() };
  expect(() => providerConsole({ features, dist, origin, relayPort: 8316, localOAuth })).toThrow();
  const relay = '<meta name="trogonai-provider-backend" content="relay">';
  const local = '<meta name="trogonai-local-oauth" content="openrouter">';
  expect(matchesProviderPage(local, 'local')).toBe(true);
  expect(matchesProviderPage(local, 'relay')).toBe(false);
  for (const markers of ['', relay + local]) {
    expect(matchesProviderPage(markers, 'relay')).toBe(false);
    expect(matchesProviderPage(markers, 'local')).toBe(false);
  }
  for (const page of ['<main>Settings</main>', '<head>' + local + '</head>']) {
    writeFileSync(join(dist, 'index.html'), page);
    expect(() => providerConsole({ features, dist, origin, relayPort: 8316 })).toThrow();
  }
});

it('never dispatches isolated OAuth endpoints from the managed Console', async () => {
  const relay = vi.fn((_req, res) => res.writeHead(200).end());
  const call = await fixture(relay);
  for (const action of ['connect', 'cancel', 'status', 'models', 'test', 'disconnect', 'workers', 'worker-access']) {
    expect((await call('POST', '/auth/chatgpt/' + action, { origin })).status).toBe(404);
  }
  expect((await call('GET', '/auth/chatgpt/finish')).status).toBe(404);
  expect((await call('POST', '/auth/provider/cancel', { origin })).status).toBe(404);
  expect(relay).not.toHaveBeenCalled();
});

it('reads accounts from the relay across Console instances and never shares browser state', async () => {
  let connected = true;
  const paths: string[] = [];
  const browser = { origin, cookie: '__Host-trogon_console=' + 's'.repeat(43) };
  const other = { origin, cookie: '__Host-trogon_console=' + 'o'.repeat(43) };
  const relayPort = await listen((req, res) => {
    paths.push(req.url!);
    if (req.headers.cookie !== browser.cookie) return res.writeHead(401).end();
    if (req.url === '/auth/provider/disconnect') {
      connected = false;
      return res.writeHead(204).end();
    }
    if (req.url === '/auth/provider/status') {
      return res.writeHead(200).end(connected ? 'active' : 'disconnected');
    }
    res.writeHead(404).end();
  });
  const first = await consoleClient(relayPort);
  const status = '/auth/provider/status';
  expect((await first('POST', status, browser)).text).toBe('active');
  const second = await consoleClient(relayPort);
  expect((await second('POST', status, browser)).text).toBe('active');
  expect((await second('POST', status, other)).status).toBe(401);
  expect((await second('POST', status, { origin })).status).toBe(401);
  expect((await second('POST', '/auth/provider/disconnect', browser)).status).toBe(204);
  expect((await first('POST', status, browser)).text).toBe('disconnected');
  expect(paths).toEqual([status, status, status, status, '/auth/provider/disconnect', status]);
});

it('publishes Compose sign-in metadata only for a configured issuer and never calls account operations', async () => {
  const localOAuth = { handle: vi.fn<RequestListener>((_, res) => res.writeHead(500).end()), session: vi.fn() };
  const gateway = '172.16.0.1';
  const composeIssuer = 'https://login.localhost:18447/realms/trogonai';
  const call = client(
    await listen(providerConsole({ features, dist, origin, localOAuth, gateway, composeIssuer })),
    origin,
  );
  const withoutIssuer = client(await listen(providerConsole({ features, dist, origin, localOAuth, gateway })), origin);
  const standalone = client(
    await listen(providerConsole({ features, dist, origin, localOAuth, composeIssuer })),
    origin,
  );
  for (const path of ['/.well-known/trogonai-authentication', '/auth/config']) {
    const reply = await call('GET', path + '?source=dashboard', { cookie: 'lang=en', authorization: 'unused' });
    expect(reply.status).toBe(200);
    expect(reply.headers['content-type']).toBe('application/json');
    expect(reply.headers['cache-control']).toBe('no-store');
    expect(reply.headers['set-cookie']).toBeUndefined();
    expect(JSON.parse(reply.text).spec).toMatchObject({
      publicOrigin: origin,
      methods: [{ kind: 'oidc', spec: { issuer: composeIssuer } }],
    });
    expect((await call('GET', path, { host: 'other.example' })).status).toBe(403);
    expect((await call('POST', path, { origin })).status).toBe(404);
    expect((await withoutIssuer('GET', path)).status).toBe(404);
    expect((await standalone('GET', path)).status).toBe(404);
  }
  expect(localOAuth.handle).not.toHaveBeenCalled();
  expect(localOAuth.session).not.toHaveBeenCalled();
});

it('only trusts the configured Docker gateway as an added local peer and still verifies host and origin', async () => {
  const gateway = '172.16.0.1';
  const handle: RequestListener = (_, res) => res.writeHead(204).end();
  const localOAuth = { handle, session: vi.fn() };
  const submit = async (peer: string, bridge?: string, change?: OutgoingHttpHeaders) => {
    const handler = providerConsole({ features, dist, origin, localOAuth, gateway: bridge });
    const port = await listen((req, res) => {
      Object.defineProperty(req.socket, 'remoteAddress', { value: peer });
      handler(req, res);
    });
    const req = request({
      host: '127.0.0.1',
      port,
      path: '/auth/chatgpt/status',
      method: 'POST',
      headers: { origin, host: 'localhost:8443', 'X-Forwarded-For': '127.0.0.1', ...change },
    });
    req.end();
    const [reply] = await once(req, 'response');
    reply.resume();
    return reply.statusCode;
  };
  expect(await submit(gateway)).toBe(403);
  expect(await submit('172.16.0.2', gateway)).toBe(403);
  expect(await submit(gateway, gateway, { host: 'other.example' })).toBe(403);
  expect(await submit(gateway, gateway, { origin: 'https://other.example' })).toBe(403);
  expect(await submit(gateway, gateway)).toBe(204);
  expect(await submit('127.0.0.1', gateway)).toBe(204);
});

const proxyOrigin = 'https://console.example';
const authorization = 'Bearer header.payload.signature';
const callbackCookie = '__Host-trogon_connector_oauth=callback';
const rpc = '/trogonai.model_access.provider_management.v1alpha1.ProviderCredentialService/ListEligibleCredentials';

it('serves direct OIDC on the public host with only the Console and callback cookies', async () => {
  const session = '__Host-trogon_console=' + 's'.repeat(43);
  const seen = vi.fn();
  const relayPort = await listen((req, res) => {
    seen(req.url, req.headers.cookie, req.headers.authorization, req.headers['x-forwarded-user']);
    if (req.url === '/auth/login') {
      return res
        .writeHead(303, { Location: 'https://identity.example/login', 'Set-Cookie': session + '; Secure; HttpOnly' })
        .end();
    }
    if (req.url === '/auth/logout') return res.writeHead(204).end();
    if (!req.headers.cookie) return res.writeHead(401).end();
    if (req.url === '/auth/session') return res.writeHead(204, { 'x-trogonai-session-seconds': '123' }).end();
    res.writeHead(303, { Location: '/provider-settings' }).end();
  });
  const handler = providerConsole({ features, dist, origin: proxyOrigin, relayPort, authMode: 'direct-oidc' });
  const port = await listen((req, res) => {
    Object.defineProperty(req.socket, 'remoteAddress', { value: '192.0.2.1', configurable: true });
    handler(req, res);
  });
  const call = client(port, proxyOrigin);
  const browser = { origin: proxyOrigin, authorization, 'x-forwarded-user': 'ignored' };
  expect(await call('GET', '/?return_to=https://other.example')).toMatchObject({
    status: 303,
    headers: { location: '/provider-settings' },
  });
  expect((await call('GET', '/provider-settings')).text).toContain(
    'name="trogonai-console-sign-in" content="required"',
  );
  expect((await call('GET', '/provider-settings', { host: 'wrong.example' })).status).toBe(403);
  for (const path of ['/auth/login', '/auth/logout', '/auth/session', rpc]) {
    expect((await call('POST', path, { ...browser, origin })).status).toBe(403);
    expect((await call('POST', path, { ...browser, host: 'wrong.example' })).status).toBe(403);
  }
  for (const path of ['/internal/board-credential', '/internal/provider-ready', '/oauth/logout', '/oauth2/sign_out']) {
    for (const method of ['GET', 'POST']) expect((await call(method, path, browser)).status).toBe(404);
  }
  expect((await call('GET', '/assets/settings-test.js', browser)).status).toBe(401);
  expect((await call('POST', '/auth/session', browser)).status).toBe(401);
  expect((await call('POST', '/auth/login', { ...browser, cookie: session + '; ' + session })).status).toBe(400);
  expect(seen).not.toHaveBeenCalled();
  expect((await call('POST', rpc, browser)).status).toBe(401);
  expect(seen).toHaveBeenLastCalledWith(rpc, undefined, undefined, undefined);
  expect(await call('POST', '/auth/login', browser)).toMatchObject({
    status: 303,
    headers: { location: 'https://identity.example/login', 'set-cookie': [session + '; Secure; HttpOnly'] },
  });
  const signedIn = { ...browser, cookie: 'unrelated=ignored; ' + session + '; ' + callbackCookie };
  const callback = '/auth/callback?code=opaque&state=opaque';
  expect(await call('GET', callback, signedIn)).toMatchObject({
    status: 303,
    headers: { location: '/provider-settings' },
  });
  expect(seen).toHaveBeenLastCalledWith(callback, session, undefined, undefined);
  expect((await call('GET', '/assets/settings-test.js', signedIn)).status).toBe(200);
  expect(seen).toHaveBeenLastCalledWith('/auth/session', session, undefined, undefined);
  await call('GET', '/auth/provider/callback', signedIn);
  expect(seen).toHaveBeenLastCalledWith(
    '/auth/provider/callback',
    session + '; ' + callbackCookie,
    undefined,
    undefined,
  );
  await call('GET', '/auth/provider/callback', { ...browser, cookie: 'unrelated=ignored; ' + callbackCookie });
  expect(seen).toHaveBeenLastCalledWith('/auth/provider/callback', callbackCookie, undefined, undefined);
  expect((await call('POST', '/auth/logout', signedIn)).status).toBe(204);
  expect(seen).toHaveBeenLastCalledWith('/auth/logout', session, undefined, undefined);
});

it('returns rejected hosted callbacks to a fixed retry page and suppresses the relay response', async () => {
  let status = 400;
  const relayPort = await listen((_, res) => {
    res.writeHead(status, { Location: 'https://wrong.example', 'Set-Cookie': 'other=ignored' }).end('private');
  });
  const port = await listen(
    providerConsole({ features, dist, origin: proxyOrigin, relayPort, authMode: 'direct-oidc' }),
  );
  const call = client(port, proxyOrigin);
  for (status of [400, 401, 403]) {
    const reply = await call('GET', '/auth/callback?error=access_denied&return_to=https://wrong.example');
    expect(reply).toMatchObject({ status: 303, headers: { location: '/provider-settings?signin=denied' }, text: '' });
    expect(reply.headers['set-cookie']).toBeUndefined();
  }
  status = 503;
  expect((await call('GET', '/auth/callback')).status).toBe(503);
});

it('checks hosted terminal Host and Origin and refuses a browser bearer as a sandbox credential', async () => {
  const handler = providerConsole({
    features: new Set(['provider-settings', 'board']),
    dist,
    origin: proxyOrigin,
    relayPort: 8316,
    authMode: 'direct-oidc',
    boardUpstream: new URL('http://127.0.0.1:1'),
  });
  const server = createServer(handler);
  server.on('upgrade', handler.upgrade);
  servers.add(server);
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const address = server.address();
  if (!address || typeof address === 'string') throw new Error('Expected loopback');
  const call = client(address.port, proxyOrigin);
  const headers = { connection: 'Upgrade', upgrade: 'websocket', origin: proxyOrigin, authorization };
  expect((await call('GET', '/v1/ws', { ...headers, host: 'wrong.example' })).status).toBe(403);
  expect((await call('GET', '/v1/ws', { ...headers, origin })).status).toBe(403);
  expect((await call('GET', '/v1/ws', headers)).status).toBe(503);
});

it('redirects the trusted proxy root only when Board is enabled', async () => {
  const relay = vi.fn();
  const relayPort = await listen(relay);
  const settingsOnly = await consoleClient(relayPort, 'trusted-proxy', proxyOrigin);
  writeFileSync(
    join(dist, '.vite', 'manifest.json'),
    JSON.stringify({
      'index.html': { file: 'assets/index-test.js' },
      'src/features/provider-settings/provider-settings.tsx': { file: 'assets/settings-test.js' },
      'src/features/teams/team-roster.tsx': { file: 'assets/team-roster.js' },
      'src/board-console.tsx': { file: 'assets/board-console-test.js' },
      'src/demo.tsx': { file: 'assets/demo-test.js' },
    }),
  );
  const port = await listen(
    providerConsole({
      features: new Set(['provider-settings', 'board']),
      dist,
      origin: proxyOrigin,
      relayPort,
      authMode: 'trusted-proxy',
      boardUpstream: new URL('http://127.0.0.1:1'),
    }),
  );
  const call = client(port, proxyOrigin);
  for (const method of ['GET', 'HEAD']) {
    expect((await settingsOnly(method, '/')).status).toBe(404);
    expect(await call(method, '/')).toMatchObject({ status: 303, headers: { location: '/boards' }, text: '' });
    expect((await call(method, '/boards')).status).toBe(200);
  }
  expect((await call('GET', '/?return_to=https://other.example')).headers.location).toBe('/boards');
  expect((await call('GET', '/', { host: 'other.example' })).status).toBe(403);
  expect((await call('POST', '/')).status).toBe(404);
  expect(relay).not.toHaveBeenCalled();
});

it.each(['oidc', 'trusted-proxy'] as const)(
  'returns %s sign-in to the Board when Provider Settings is disabled',
  async (authMode) => {
    writeFileSync(
      join(dist, '.vite', 'manifest.json'),
      JSON.stringify({
        'index.html': { file: 'assets/index-test.js' },
        'src/features/provider-settings/provider-settings.tsx': { file: 'assets/settings-test.js' },
        'src/features/teams/team-roster.tsx': { file: 'assets/team-roster.js' },
        'src/board-console.tsx': { file: 'assets/board-console-test.js' },
        'src/demo.tsx': { file: 'assets/demo-test.js' },
      }),
    );
    const relay = vi.fn<RequestListener>((_, res) => res.writeHead(500).end());
    const call = client(
      await listen(
        providerConsole({
          features: new Set(['board']),
          dist,
          origin,
          relayPort: await listen(relay),
          authMode,
          boardUpstream: new URL('http://127.0.0.1:1'),
        }),
      ),
      origin,
    );
    for (const method of ['GET', 'HEAD']) {
      for (const path of ['/provider-settings', '/provider-settings/', '/provider-settings?return_to=//other.test']) {
        expect(await call(method, path)).toMatchObject({ status: 303, headers: { location: '/boards' }, text: '' });
      }
      expect((await call(method, '/boards')).status).toBe(200);
    }
    expect((await call('POST', '/provider-settings', { origin })).status).toBe(404);
    expect((await call('GET', '/assets/settings-test.js')).status).toBe(404);
    expect(relay).not.toHaveBeenCalled();
  },
);

it('checks proxy sessions at the Rust relay before serving private settings code', async () => {
  const seen = vi.fn();
  let status = 200;
  const relayPort = await listen((req, res) => {
    seen(req.method, req.url, req.headers.authorization, req.headers.cookie);
    res.writeHead(status, { 'Content-Type': 'application/json' }).end('{}');
  });
  const call = await consoleClient(relayPort, 'trusted-proxy', proxyOrigin);
  const asset = '/assets/settings-test.js';
  const headers = { authorization, cookie: 'session=ignored' };
  const page = await call('GET', '/provider-settings');
  expect(page.text).toContain('name="trogonai-console-sign-in" content="trusted-proxy"');
  expect((await call('GET', '/assets/index-test.js')).status).toBe(200);
  expect((await call('GET', asset)).status).toBe(401);
  expect((await call('GET', asset, { Authorization: [authorization, authorization] })).status).toBe(401);
  expect(seen).not.toHaveBeenCalled();
  expect((await call('GET', asset, headers)).text).toBe('export {}');
  expect(seen).toHaveBeenCalledExactlyOnceWith('GET', '/auth/session', authorization, undefined);
  for (const code of [401, 403, 302, 503]) {
    status = code;
    expect(await call('GET', asset, headers)).toMatchObject({ status: code === 302 ? 503 : code, text: '' });
  }
});

it('forwards the proxy bearer only on allowed protected requests and the binding cookie only on callbacks', async () => {
  const seen = vi.fn();
  const relayPort = await listen((req, res) => {
    seen(
      req.url,
      req.headers.authorization,
      req.headers.cookie,
      req.headers['x-forwarded-user'],
      req.headers['x-auth-request-email'],
    );
    res.writeHead(204).end();
  });
  const call = await consoleClient(relayPort, 'trusted-proxy', proxyOrigin);
  const headers = {
    origin: proxyOrigin,
    authorization,
    cookie: 'proxy=ignored; ' + callbackCookie + '; other=ignored',
    'x-forwarded-user': 'untrusted',
    'x-auth-request-email': 'untrusted',
  };
  for (const path of ['/.well-known/trogonai-authentication?test', '/auth/config', '/auth/session']) {
    expect((await call('GET', path, headers)).status).toBe(204);
    expect(seen).toHaveBeenLastCalledWith(
      path,
      path === '/auth/session' ? authorization : undefined,
      undefined,
      undefined,
      undefined,
    );
  }
  for (const path of [
    rpc,
    '/auth/provider/status',
    '/auth/provider/connect',
    '/auth/provider/reconnect',
    '/auth/provider/test',
    '/auth/provider/disconnect',
  ]) {
    expect((await call('POST', path, headers)).status).toBe(204);
    expect(seen).toHaveBeenLastCalledWith(path, authorization, undefined, undefined, undefined);
  }
  for (const [method, path] of [
    ['GET', '/auth/provider/callback?error=access_denied'],
    ['POST', '/auth/provider/callback'],
  ]) {
    expect((await call(method, path, headers)).status).toBe(204);
    expect(seen).toHaveBeenLastCalledWith(path, authorization, callbackCookie, undefined, undefined);
  }
});

it('fails closed on missing or ambiguous proxy credentials, incorrect origins and unrecognized routes', async () => {
  const relay = vi.fn((_req, res) => res.writeHead(204).end());
  const call = await consoleClient(await listen(relay), 'trusted-proxy');
  for (const credential of [
    undefined,
    'Basic invalid',
    'Bearer opaque',
    'Bearer a.b.',
    authorization + ', ' + authorization,
    [authorization, authorization],
  ]) {
    const headers = {
      origin,
      'x-forwarded-user': 'untrusted',
      cookie: 'session=ignored',
      ...(credential && { Authorization: credential }),
    };
    expect((await call('GET', '/auth/session', headers)).status).toBe(401);
    expect((await call('POST', rpc, headers)).status).toBe(401);
    expect((await call('POST', '/auth/provider/status', headers)).status).toBe(401);
  }
  expect((await call('POST', rpc, { authorization })).status).toBe(403);
  expect((await call('POST', rpc, { authorization, origin: proxyOrigin })).status).toBe(403);
  expect((await call('GET', '/auth/session', { authorization, host: 'wrong.example' })).status).toBe(403);
  expect(
    (await call('GET', '/auth/provider/callback', { authorization, cookie: callbackCookie + '; ' + callbackCookie }))
      .status,
  ).toBe(400);
  for (const path of ['/auth/login', '/auth/logout', '/auth/session', '/auth/provider/other', rpc + '?path=1']) {
    expect((await call('POST', path, { origin, authorization })).status).toBe(404);
  }
  for (const path of ['/auth/session?test', '/auth/callback?test', '/oauth/logout', '/internal/provider-ready']) {
    expect((await call('GET', path, { authorization })).status).toBe(404);
  }
  expect(relay).not.toHaveBeenCalled();
});

it('keeps bearer credentials and the proxy session endpoint out of direct OIDC', async () => {
  const seen = vi.fn();
  const call = await fixture((req, res) => {
    seen(req.headers.authorization, req.headers.cookie);
    res.writeHead(204).end();
  });
  expect((await call('GET', '/auth/session', { authorization })).status).toBe(404);
  expect((await call('POST', rpc, { origin, authorization, cookie: 'lang=en' })).status).toBe(204);
  expect(seen).toHaveBeenCalledExactlyOnceWith(undefined, undefined);
});

it('requires HTTPS and a loopback peer even behind a trusted proxy', async () => {
  const options = { features, dist, relayPort: 8316, authMode: 'trusted-proxy' } as const;
  for (const value of ['http://console.example', proxyOrigin + '/', proxyOrigin + '/path', proxyOrigin + '?test']) {
    expect(() => providerConsole({ ...options, origin: value })).toThrow();
  }
  const handler = providerConsole({ ...options, origin: proxyOrigin });
  const port = await listen((req, res) => {
    Object.defineProperty(req.socket, 'remoteAddress', { value: '172.16.0.2' });
    handler(req, res);
  });
  const req = request({
    host: '127.0.0.1',
    port,
    path: '/auth/session',
    headers: { host: 'console.example', authorization, 'x-forwarded-for': '127.0.0.1' },
  });
  req.end();
  const [reply] = await once(req, 'response');
  reply.resume();
  expect(reply.statusCode).toBe(403);
});

it('passes one session tag only on proxy POSTs and returns only the fixed mismatch marker', async () => {
  const seen = vi.fn();
  const relayPort = await listen((req, res) => {
    seen(req.headers.authorization, req.headers['trogonai-session']);
    res.writeHead(409, { 'TrogonAI-Session': req.url === rpc ? 'mismatch' : 'other' }).end();
  });
  const proxy = await consoleClient(relayPort, 'trusted-proxy');
  const direct = await consoleClient(relayPort);
  const headers = { origin, authorization: authorization.toLowerCase(), 'TrogonAI-Session': 'opaque-tag' };
  const reply = await proxy('POST', rpc, headers);
  expect(reply.status).toBe(409);
  expect(reply.headers['trogonai-session']).toBe('mismatch');
  expect(seen).toHaveBeenLastCalledWith(headers.authorization, 'opaque-tag');
  for (const invalid of [['one', 'two'], 'one,two']) {
    const rejected = await proxy('POST', rpc, { ...headers, 'TrogonAI-Session': invalid });
    expect(rejected.status).toBe(409);
    expect(rejected.headers['trogonai-session']).toBe('mismatch');
  }
  expect(seen).toHaveBeenCalledOnce();
  expect((await proxy('GET', '/auth/session', headers)).headers['trogonai-session']).toBeUndefined();
  expect(seen).toHaveBeenLastCalledWith(headers.authorization, undefined);
  expect((await proxy('GET', '/auth/config', headers)).headers['trogonai-session']).toBeUndefined();
  expect(seen).toHaveBeenLastCalledWith(undefined, undefined);
  expect((await direct('POST', rpc, headers)).headers['trogonai-session']).toBeUndefined();
  expect(seen).toHaveBeenLastCalledWith(undefined, undefined);
});

it.each(['oidc', 'trusted-proxy'] as const)(
  'defaults to no pages, discovery or APIs even with %s configured',
  async (authMode) => {
    const relay = vi.fn<RequestListener>((_, res) => res.writeHead(500).end());
    const relayPort = await listen(relay);
    const call = client(await listen(providerConsole({ dist, origin, relayPort, authMode })), origin);
    for (const path of [
      '/provider-settings',
      '/assets/index-test.js',
      '/assets/settings-test.js',
      '/auth/config',
      '/api/capabilities',
      '/auth/session',
      '/auth/callback',
    ]) {
      expect((await call('GET', path, { authorization })).status).toBe(404);
    }
    for (const path of ['/auth/login', '/auth/provider/connect', '/auth/provider/disconnect', rpc]) {
      expect((await call('POST', path, { origin, authorization })).status).toBe(404);
    }
    expect(relay).not.toHaveBeenCalled();
  },
);

it.each(['oidc', 'trusted-proxy'] as const)(
  'restricts %s capabilities to the authenticated relay feature set',
  async (authMode) => {
    let active = true;
    const relayPort = await listen((req, res) => {
      if (!active || req.url !== '/auth/session') return res.writeHead(401).end();
      if (authMode === 'oidc') return res.writeHead(204, { 'x-trogonai-session-seconds': '300' }).end();
      res.writeHead(200, { 'content-type': 'application/json' }).end('{}');
    });
    const call = client(
      await listen(
        providerConsole({
          dist,
          origin,
          relayPort,
          authMode,
          features: new Set([
            'board',
            'provider-settings',
            'gateway',
            'request-history',
            'worker-access',
            'setup',
            'sample-dashboard',
          ]),
        }),
      ),
      origin,
    );
    const headers = authMode === 'oidc' ? { cookie: '__Host-trogon_console=' + 's'.repeat(43) } : { authorization };
    const path = '/api/capabilities';
    expect((await call('GET', path)).status).toBe(401);
    const reply = await call('GET', path, headers);
    expect(reply.headers['cache-control']).toBe('no-store');
    expect(JSON.parse(reply.text)).toEqual({ kind: 'DashboardFeatures', spec: { enabled: ['provider-settings'] } });
    expect((await call('GET', '/gateway', headers)).status).toBe(404);
    expect((await call('POST', '/auth/chatgpt/workers', { ...headers, origin })).status).toBe(404);
    active = false;
    expect((await call('GET', path, headers)).status).toBe(401);
  },
);

it('redirects Vite visitors only to opted-in pages and discards untrusted return destinations', async () => {
  const off = client(await listen(dashboardRedirect('8444', undefined, new Set(['board']))), origin);
  const settings = client(await listen(dashboardRedirect('8444', undefined, features)), origin);
  const gateway = client(
    await listen(dashboardRedirect('8444', undefined, new Set(['provider-settings', 'gateway']))),
    origin,
  );
  for (const path of [
    '/',
    '/index.html',
    '/dashboard.toml',
    '/provider-settings',
    '/gateway',
    '/projects/123',
    '/setup',
  ]) {
    expect((await off('GET', path)).status).toBe(404);
  }
  expect(await settings('HEAD', '/')).toMatchObject({
    status: 303,
    headers: { location: 'https://localhost:8444/provider-settings' },
  });
  expect((await settings('GET', '/gateway?enabled=true')).status).toBe(404);
  expect(await gateway('GET', '/gateway?return_to=https://other.example')).toMatchObject({
    status: 303,
    headers: { location: 'https://localhost:8444/gateway' },
  });
  expect((await gateway('GET', '/projects/123')).status).toBe(404);
  expect((await gateway('GET', '/assets/settings.js')).status).toBe(404);
  expect((await gateway('GET', '/dashboard.toml')).status).toBe(404);
});

const workflowRpc = '/' + workflowService + '/ControlRun';
const workflowHeaders = {
  origin,
  'content-type': 'application/proto',
  'connect-protocol-version': '1',
  'trogonai-session': 'shown',
};

it('keeps workflow exposure in sync with reviewed unary RPCs and permits only a literal loopback port', () => {
  const service = workflowManagement.WorkflowManagementService;
  expect(service.typeName).toBe(workflowService);
  expect(new Set(service.methods.map((method) => '/' + service.typeName + '/' + method.name))).toEqual(workflowPaths);
  expect(service.methods.every((method) => method.methodKind === 'unary')).toBe(true);
  expect(upstreamPort('WORKFLOWS', undefined)).toBeUndefined();
  expect(upstreamPort('WORKFLOWS', 'http://127.0.0.1:8754/')).toBe(8754);
  for (const value of [
    'http://127.0.0.1:0',
    'http://127.0.0.1:65536',
    'http://example.com:8754',
    'http://user@127.0.0.1:8754',
    'http://127.0.0.1:8754/path',
    'http://127.0.0.1:8754?test',
    'http://127.0.0.1:8754#fragment',
  ])
    expect(() => upstreamPort('WORKFLOWS', value)).toThrow();
});

it('requires both workflow opt-ins for the route, protected bundle and service', async () => {
  const relayPort = await listen((_, res) => res.writeHead(500).end());
  for (const config of [
    { features: new Set(['workflows'] as const) },
    { features, workflowUpstream: 'http://127.0.0.1:1234' },
  ]) {
    const call = client(await listen(providerConsole({ dist, origin, relayPort, ...config })), origin);
    expect((await call('GET', '/workflows')).status).toBe(404);
    expect((await call('GET', '/assets/workflows-test.js')).status).toBe(404);
    expect((await call('POST', workflowRpc, workflowHeaders)).status).toBe(404);
  }
});

it.each(['oidc', 'trusted-proxy'] as const)(
  'returns %s sign-in to Workflows when Board is configured but disabled',
  async (authMode) => {
    const relay = vi.fn<RequestListener>((_, res) => res.writeHead(500).end());
    const call = client(
      await listen(
        providerConsole({
          features: new Set(['workflows']),
          dist,
          origin,
          relayPort: await listen(relay),
          authMode,
          boardUpstream: new URL('http://127.0.0.1:1'),
          workflowUpstream: 'http://127.0.0.1:1234',
        }),
      ),
      origin,
    );
    for (const path of ['/', '/provider-settings']) {
      expect(await call('GET', path)).toMatchObject({ status: 303, headers: { location: '/workflows' } });
    }
    expect((await call('GET', '/boards')).status).toBe(404);
    expect(relay).not.toHaveBeenCalled();
  },
);

async function workflowProxy(upstream: RequestListener) {
  const workflowUpstream = 'http://127.0.0.1:' + (await listen(upstream));
  const relayPort = await listen((req, res) => {
    if (req.url !== '/auth/session' || req.headers.authorization !== authorization) return res.writeHead(401).end();
    if (req.headers['trogonai-session'] === 'stale')
      return res.writeHead(409, { 'trogonai-session': 'mismatch' }).end();
    res.writeHead(200, { 'content-type': 'application/json' }).end('{}');
  });
  return client(
    await listen(
      providerConsole({
        features: new Set(['workflows']),
        dist,
        origin,
        relayPort,
        authMode: 'trusted-proxy',
        workflowUpstream,
      }),
    ),
    origin,
  );
}

it.each([
  { type: 'application/json; charset=utf-8', upstream: 400, expected: 'application/json', status: 400 },
  { type: 'application/json', upstream: 503, expected: 'application/json', status: 503 },
  { type: 'application/json', upstream: 200, expected: undefined, status: 502 },
  { type: 'application/proto', upstream: 400, expected: undefined, status: 502 },
  { type: 'application/json', upstream: 302, expected: undefined, status: 502 },
  { type: 'application/json', upstream: 600, expected: undefined, status: 502 },
  { type: 'application/proto', upstream: 200, expected: 'application/proto', status: 200 },
  { type: 'text/html', upstream: 200, expected: undefined, status: 502 },
  { type: ['application/proto', 'text/html'], upstream: 200, expected: undefined, status: 502 },
])('limits workflow responses for $upstream $type', async ({ type, upstream, expected, status }) => {
  const call = await workflowProxy((_, res) => {
    res.setHeader('content-type', type);
    res.writeHead(upstream, { 'x-upstream': 'private' }).end('reply');
  });
  const reply = await call('POST', workflowRpc, { ...workflowHeaders, authorization });
  expect(reply.status).toBe(status);
  expect(reply.headers['content-type']).toBe(expected);
  expect(reply.headers['x-upstream']).toBeUndefined();
  expect(reply.text).toBe(expected ? 'reply' : '');
});

it('checks the proxy session, strips ambient credentials and forwards only exact workflow calls', async () => {
  const received = vi.fn();
  const call = await workflowProxy((req, res) => {
    received(req.url, req.headers);
    res
      .writeHead(200, { 'content-type': 'application/proto', 'set-cookie': 'ignore=1', location: '/other' })
      .end('reply');
  });
  const headers = { ...workflowHeaders, authorization, cookie: 'ignored=1', 'x-tenant': 'untrusted' };
  expect((await call('GET', '/')).headers.location).toBe('/workflows');
  expect((await call('GET', '/workflows')).text).toContain('content="workflows"');
  expect((await call('GET', '/assets/workflows-test.js')).status).toBe(401);
  expect((await call('GET', '/assets/workflows-test.js', { authorization })).status).toBe(200);
  for (const path of [workflowRpc + '?x', workflowRpc + '/', workflowRpc + 'Other'])
    expect((await call('POST', path, headers)).status).toBe(404);
  expect((await call('GET', workflowRpc, headers)).status).toBe(404);
  expect((await call('POST', workflowRpc, { ...headers, origin: 'https://other.example' })).status).toBe(403);
  expect(
    (await call('POST', workflowRpc, { ...workflowHeaders, Authorization: [authorization, authorization] })).status,
  ).toBe(401);
  expect(await call('POST', workflowRpc, { ...headers, 'trogonai-session': 'stale' })).toMatchObject({
    status: 409,
    headers: { 'trogonai-session': 'mismatch' },
  });
  expect((await call('POST', workflowRpc, { ...headers, 'content-type': 'text/plain' })).status).toBe(415);
  expect(received).not.toHaveBeenCalled();
  const reply = await call('POST', workflowRpc, headers, 'body');
  expect(reply).toMatchObject({ status: 200, text: 'reply' });
  expect(reply.headers['set-cookie']).toBeUndefined();
  expect(reply.headers.location).toBeUndefined();
  expect(received).toHaveBeenCalledExactlyOnceWith(workflowRpc, expect.objectContaining({ origin, authorization }));
  for (const key of ['cookie', 'x-tenant', 'trogonai-session']) expect(received.mock.calls[0][1][key]).toBeUndefined();
});

it.each([
  { feature: 'workflows', path: workflowRpc, option: 'workflowUpstream' },
  { feature: 'teams', path: getTeamPath, option: 'teamUpstream' },
  {
    feature: 'teams',
    path: '/' + teamCollaborationService + '/GetActivity',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamCollaborationService + '/ControlHandoff',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamCollaborationService + '/GetDirectRoutes',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamCollaborationService + '/SetDirectRoutes',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamCollaborationService + '/GetHandoffHistory',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamCollaborationService + '/GetReviewCycle',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamChannelService + '/CreateChannel',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamChannelService + '/JoinChannel',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamChannelService + '/LeaveChannel',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamChannelService + '/ArchiveChannel',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamChannelService + '/PrepareChannelRotation',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamChannelService + '/RotateChannel',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamChannelService + '/PostToChannel',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamChannelService + '/AdvanceReaderCursor',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamChannelService + '/ReadChannel',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamRoleService + '/GetRoleGrant',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamRoleService + '/ReduceRoleGrant',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamRoleService + '/RevokeRoleGrant',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamDelegationService + '/GetDelegation',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamDelegationService + '/GrantDelegation',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamDelegationService + '/ReduceDelegation',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamDelegationService + '/RevokeDelegation',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamWorkService + '/OfferWork',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamWorkService + '/OfferPrivateWork',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamWorkService + '/CancelWork',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamWorkService + '/GetWork',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamJobService + '/OpenJob',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamJobService + '/CancelJob',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamJobService + '/GetJob',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamInputService + '/GetSessionInput',
    option: 'teamUpstream',
  },
  {
    feature: 'teams',
    path: '/' + teamInputService + '/AnswerSessionInput',
    option: 'teamUpstream',
  },
] as const)(
  'uses only the session credential for $feature $path and rejects a stale tab',
  async ({ feature, path, option }) => {
    const received = vi.fn();
    const upstream =
      'http://127.0.0.1:' +
      (await listen((req, res) => {
        received(req.headers.authorization, req.headers.cookie, req.headers.origin);
        res.writeHead(200, { 'content-type': 'application/proto' }).end();
      }));
    const cookie = '__Host-trogon_console=' + 's'.repeat(43);
    const relayPort = await listen((req, res) => {
      if (req.headers.cookie !== cookie || req.headers.origin !== origin) return res.writeHead(401).end();
      if (req.url === '/auth/session') return res.writeHead(204, { 'x-trogonai-session-seconds': '900' }).end();
      if (req.url === '/internal/board-credential')
        return res.writeHead(200).end(JSON.stringify({ token: authorization.slice(7) }));
      res.writeHead(404).end();
    });
    const call = client(
      await listen(providerConsole({ features: new Set([feature]), dist, origin, relayPort, [option]: upstream })),
      origin,
    );
    const tag = (await call('POST', '/auth/session', { origin, cookie })).headers['trogonai-session'];
    const headers = { ...workflowHeaders, cookie, authorization: 'ignored' };
    expect((await call('POST', path, headers)).status).toBe(409);
    expect(received).not.toHaveBeenCalled();
    expect((await call('POST', path, { ...headers, 'trogonai-session': tag })).status).toBe(200);
    expect(received).toHaveBeenCalledExactlyOnceWith(authorization, undefined, origin);
  },
);

it('sends the exact review decision through the hosted Console and stops when the session is lost', async () => {
  const ref = { projectId: 'shop', teamId: 'checkout', handoffId: 'handoff-1' };
  const pending = {
    requestId: 'req-1',
    handoffId: ref.handoffId,
    revision: 3n,
    expiresAtMs: 4102444800000n,
    state: 'pending',
  };
  const answered = { ...pending, state: 'answered', revision: 4n, choice: 'security' };
  const getPath = '/' + teamInputService + '/GetSessionInput';
  const answerPath = '/' + teamInputService + '/AnswerSessionInput';
  const received: Array<{ path?: string; body: Buffer; signed: boolean; privateHeaders: boolean }> = [];
  const upstream = await listen(async (req, res) => {
    const parts: Buffer[] = [];
    for await (const part of req) parts.push(part);
    received.push({
      path: req.url,
      body: Buffer.concat(parts),
      signed: req.headers.authorization === authorization,
      privateHeaders: 'cookie' in req.headers || 'trogonai-session' in req.headers,
    });
    const response =
      req.url === answerPath
        ? toBinary(
            teamInput.AnswerSessionInputResponseSchema,
            create(teamInput.AnswerSessionInputResponseSchema, { input: answered }),
          )
        : toBinary(
            teamInput.GetSessionInputResponseSchema,
            create(teamInput.GetSessionInputResponseSchema, {
              input: received.length === 1 ? pending : answered,
            }),
          );
    res.writeHead(200, { 'content-type': 'application/proto', 'set-cookie': 'ignored=1' }).end(response);
  });
  let active = true;
  const cookie = '__Host-trogon_console=' + 's'.repeat(43);
  const relayPort = await listen((req, res) => {
    if (!active || req.headers.cookie !== cookie || req.headers.origin !== origin) return res.writeHead(401).end();
    if (req.url === '/auth/session') return res.writeHead(204, { 'x-trogonai-session-seconds': '900' }).end();
    if (req.url === '/internal/board-credential')
      return res.writeHead(200).end(JSON.stringify({ token: authorization.slice('Bearer '.length) }));
    res.writeHead(404).end();
  });
  const call = client(
    await listen(
      providerConsole({
        features: new Set(['teams']),
        dist,
        origin,
        relayPort,
        teamUpstream: 'http://127.0.0.1:' + upstream,
      }),
    ),
    origin,
  );
  const tag = (await call('POST', '/auth/session', { origin, cookie })).headers['trogonai-session'];
  if (typeof tag !== 'string' || !tag) throw new Error('Missing Console session tag');

  // Deliver browser requests over loopback. The gateway still contacts the relay itself.
  const realFetch = globalThis.fetch;
  onTestFinished(() => {
    vi.unstubAllGlobals();
  });
  vi.stubGlobal('fetch', async (url: string, init: RequestInit) => {
    const target = new URL(url);
    if (target.hostname === '127.0.0.1') return realFetch(url, init);
    expect(target.origin).toBe(window.location.origin);
    const headers = new Headers(init.headers);
    expect(headers.get('trogonai-session') === tag).toBe(true);
    expect(headers.has('authorization')).toBe(false);
    expect(init.credentials).toBe('same-origin');
    if (init.method !== 'POST' || !(init.body instanceof Uint8Array)) throw new Error('Expected binary POST');
    const reply = await call(
      init.method,
      target.pathname,
      { ...Object.fromEntries(headers), origin, cookie },
      init.body,
    );
    expect(reply.headers['set-cookie']).toBeUndefined();
    return new Response(new Uint8Array(reply.bytes), {
      status: reply.status,
      headers: { 'content-type': reply.headers['content-type'] ?? '' },
    });
  });
  const reviews = sessionInputClient(tag);
  const decision = {
    ...ref,
    requestId: pending.requestId,
    expectedRevision: pending.revision,
    decision: 'security' as const,
  };
  await expect(reviews.getSessionInput(ref)).resolves.toEqual(pending);
  await expect(reviews.answerSessionInput(decision)).resolves.toEqual(answered);
  await expect(reviews.getSessionInput(ref)).resolves.toEqual(answered);
  active = false;
  await expect(reviews.getSessionInput(ref)).rejects.toMatchObject({ code: Code.Unauthenticated });
  await expect(reviews.answerSessionInput(decision)).rejects.toMatchObject({ code: Code.Unauthenticated });
  expect(received.map((request) => request.path)).toEqual([getPath, answerPath, getPath]);
  for (const request of received) expect(request).toMatchObject({ signed: true, privateHeaders: false });
  const scope = { projectId: { value: ref.projectId }, teamId: { value: ref.teamId }, handoffId: ref.handoffId };
  for (const read of [received[0], received[2]]) {
    expect(fromBinary(teamInput.GetSessionInputRequestSchema, read.body)).toEqual(
      create(teamInput.GetSessionInputRequestSchema, scope),
    );
  }
  expect(fromBinary(teamInput.AnswerSessionInputRequestSchema, received[1].body)).toEqual(
    create(teamInput.AnswerSessionInputRequestSchema, { ...decision, ...scope }),
  );
});

it('exposes GetTeam, TeamCollaboration, TeamChannel and operator work/job methods only with both teams opt-ins', async () => {
  const service = teams.TeamService;
  expect(getTeamPath).toBe('/' + service.typeName + '/' + service.method.getTeam.name);
  expect(service.method.getTeam.methodKind).toBe('unary');
  expect(teamMembershipPaths).toEqual(
    new Set(
      ['createTeam', 'addMember', 'removeMember'].map(
        (name) =>
          '/' + service.typeName + '/' + service.method[name as 'createTeam' | 'addMember' | 'removeMember'].name,
      ),
    ),
  );
  expect(
    ['createTeam', 'addMember', 'removeMember'].every(
      (name) => service.method[name as 'createTeam' | 'addMember' | 'removeMember'].methodKind === 'unary',
    ),
  ).toBe(true);
  const collaboration = teamCollaboration.TeamCollaborationService;
  expect(collaboration.typeName).toBe(teamCollaborationService);
  expect(new Set(collaboration.methods.map((method) => '/' + collaboration.typeName + '/' + method.name))).toEqual(
    teamCollaborationPaths,
  );
  expect(collaboration.methods.every((method) => method.methodKind === 'unary')).toBe(true);
  expect(collaboration.method.getReviewCycle.methodKind).toBe('unary');
  const channels = teamChannel.TeamChannelService;
  expect(channels.typeName).toBe(teamChannelService);
  expect(new Set(channels.methods.map((method) => '/' + channels.typeName + '/' + method.name))).toEqual(
    teamChannelPaths,
  );
  expect(channels.methods.every((method) => method.methodKind === 'unary')).toBe(true);
  const roles = teamRole.TeamRoleService;
  expect(roles.typeName).toBe(teamRoleService);
  expect(new Set(roles.methods.map((method) => '/' + roles.typeName + '/' + method.name))).toEqual(teamRolePaths);
  expect(roles.methods.every((method) => method.methodKind === 'unary')).toBe(true);
  const delegations = teamRole.TeamDelegationService;
  expect(delegations.typeName).toBe(teamDelegationService);
  expect(new Set(delegations.methods.map((method) => '/' + delegations.typeName + '/' + method.name))).toEqual(
    teamDelegationPaths,
  );
  expect(delegations.methods.every((method) => method.methodKind === 'unary')).toBe(true);
  const work = teamWork.TeamWorkService;
  expect(work.typeName).toBe(teamWorkService);
  expect(teamWorkPaths).toEqual(
    new Set(
      ['OfferWork', 'OfferPrivateWork', 'CancelWork', 'GetWork'].map((method) => '/' + teamWorkService + '/' + method),
    ),
  );
  expect(
    ['offerWork', 'offerPrivateWork', 'cancelWork', 'getWork'].every(
      (name) => work.method[name as 'offerWork' | 'offerPrivateWork' | 'cancelWork' | 'getWork'].methodKind === 'unary',
    ),
  ).toBe(true);
  expect(work.method.claimWork.methodKind).toBe('unary');
  expect(work.method.claimPrivateWork.methodKind).toBe('unary');
  expect(teamWorkPaths.has('/' + teamWorkService + '/ClaimPrivateWork')).toBe(false);
  expect(teamWorkPaths.has('/' + teamWorkService + '/ClaimWork')).toBe(false);
  const jobs = teamJob.TeamJobService;
  expect(jobs.typeName).toBe(teamJobService);
  expect(teamJobPaths).toEqual(
    new Set(['OpenJob', 'CancelJob', 'GetJob'].map((method) => '/' + teamJobService + '/' + method)),
  );
  expect(
    ['openJob', 'cancelJob', 'getJob'].every(
      (name) => jobs.method[name as 'openJob' | 'cancelJob' | 'getJob'].methodKind === 'unary',
    ),
  ).toBe(true);
  expect(jobs.method.submitStepResult.methodKind).toBe('unary');
  expect(teamJobPaths.has('/' + teamJobService + '/SubmitStepResult')).toBe(false);
  const inputs = teamInput.TeamInputService;
  expect(inputs.typeName).toBe(teamInputService);
  expect(teamInputPaths).toEqual(
    new Set(['GetSessionInput', 'AnswerSessionInput'].map((method) => '/' + teamInputService + '/' + method)),
  );
  expect(
    ['getSessionInput', 'answerSessionInput'].every(
      (name) => inputs.method[name as 'getSessionInput' | 'answerSessionInput'].methodKind === 'unary',
    ),
  ).toBe(true);
  expect(inputs.method.requestSessionInput.methodKind).toBe('unary');
  expect(teamInputPaths.has('/' + teamInputService + '/RequestSessionInput')).toBe(false);
  expect(() => upstreamPort('TEAMS', 'https://other.example:443')).toThrow(/TEAMS/);
  const relayPort = await listen((_, res) => res.writeHead(500).end());
  for (const config of [
    { features: new Set(['teams'] as const) },
    { features, teamUpstream: 'http://127.0.0.1:1234' },
  ]) {
    const call = client(await listen(providerConsole({ dist, origin, relayPort, ...config })), origin);
    expect((await call('GET', '/teams')).status).toBe(404);
    expect((await call('GET', '/assets/team-roster.js')).status).toBe(404);
    expect((await call('POST', getTeamPath, workflowHeaders)).status).toBe(404);
    for (const path of [
      ...teamMembershipPaths,
      ...teamCollaborationPaths,
      ...teamChannelPaths,
      ...teamWorkPaths,
      ...teamJobPaths,
      ...teamInputPaths,
    ])
      expect((await call('POST', path, workflowHeaders)).status).toBe(404);
  }
});

it('binds Team RPCs to the verified session, drops caller metadata and keeps membership writes off the Console', async () => {
  const seen = vi.fn();
  const upstream = await listen((req, res) => {
    seen(req.url, req.headers);
    res.writeHead(200, { 'content-type': 'application/proto', 'set-cookie': 'ignored=1' }).end('reply');
  });
  const relayPort = await listen((req, res) => {
    if (req.url !== '/auth/session' || req.headers.authorization !== authorization) return res.writeHead(401).end();
    if (req.headers['trogonai-session'] === 'stale')
      return res.writeHead(409, { 'trogonai-session': 'mismatch' }).end();
    res.writeHead(200, { 'content-type': 'application/json' }).end('{}');
  });
  const call = client(
    await listen(
      providerConsole({
        features: new Set(['teams']),
        dist,
        origin,
        relayPort,
        authMode: 'trusted-proxy',
        teamUpstream: 'http://127.0.0.1:' + upstream,
      }),
    ),
    origin,
  );
  expect((await call('GET', '/')).headers.location).toBe('/teams');
  expect((await call('GET', '/teams/')).text).toContain('content="teams"');
  expect((await call('GET', '/assets/team-roster.js')).status).toBe(401);
  expect((await call('GET', '/assets/team-roster.js', { authorization })).status).toBe(200);
  expect((await call('GET', '/assets/demo-test.js', { authorization })).status).toBe(404);
  expect(JSON.parse((await call('GET', '/api/capabilities', { authorization })).text)).toEqual({
    kind: 'DashboardFeatures',
    spec: { enabled: ['teams'] },
  });
  const headers = {
    ...workflowHeaders,
    authorization,
    cookie: 'ignored=1',
    'x-tenant': 'fake',
    'x-forwarded-user': 'other',
  };
  const teamRpcPaths = [
    getTeamPath,
    ...teamCollaborationPaths,
    ...teamChannelPaths,
    ...teamWorkPaths,
    ...teamJobPaths,
    ...teamInputPaths,
  ];
  for (const target of [
    workflowRpc,
    getTeamPath + '?x',
    getTeamPath + '/',
    ...teamMembershipPaths,
    ...[...teamMembershipPaths].map((path) => path + '/'),
    ...['SendHandoff', 'ListPrivate'].map((name) => '/' + teamCollaborationService + '/' + name),
    ...['CreateChannel', 'ReadChannel', 'ListChannels'].map((name) => '/' + teamChannelService + '/' + name + '/'),
    ...['AssignRoleGrant', 'GetRoleGrant/', 'RevokeRoleGrant/'].map((name) => '/' + teamRoleService + '/' + name),
    ...['PublishCeiling', 'GetDelegation/', 'RevokeDelegation/'].map(
      (name) => '/' + teamDelegationService + '/' + name,
    ),
    ...['ClaimWork', 'ClaimPrivateWork', 'RenewWork', 'CompleteWork'].map((name) => '/' + teamWorkService + '/' + name),
    ...['OfferWork', 'OfferPrivateWork', 'GetWork'].map((name) => '/' + teamWorkService + '/' + name + '/'),
    ...['SubmitStepResult', 'SubmitReview'].map((name) => '/' + teamJobService + '/' + name),
    ...['OpenJob', 'GetJob'].map((name) => '/' + teamJobService + '/' + name + '/'),
    ...['RequestSessionInput'].map((name) => '/' + teamInputService + '/' + name),
    ...['GetSessionInput', 'AnswerSessionInput'].map((name) => '/' + teamInputService + '/' + name + '/'),
  ])
    expect((await call('POST', target, headers)).status).toBe(404);
  for (const path of teamRpcPaths) {
    expect((await call('GET', path, headers)).status).toBe(404);
    expect((await call('POST', path, workflowHeaders)).status).toBe(401);
    expect((await call('POST', path, { ...headers, origin: 'https://other.example' })).status).toBe(403);
    expect((await call('POST', path, { ...headers, 'trogonai-session': 'stale' })).status).toBe(409);
  }
  expect(seen).not.toHaveBeenCalled();
  for (const path of teamRpcPaths) {
    seen.mockClear();
    const result = await call('POST', path, headers, 'body');
    expect(result).toMatchObject({ status: 200, text: 'reply' });
    expect(result.headers['cache-control']).toBe('no-store');
    expect(result.headers['set-cookie']).toBeUndefined();
    expect(seen).toHaveBeenCalledExactlyOnceWith(path, expect.objectContaining({ origin, authorization }));
    for (const key of ['cookie', 'x-tenant', 'x-forwarded-user', 'trogonai-session'])
      expect(seen.mock.calls[0][1][key]).toBeUndefined();
  }
});

it('routes CreateTeam, AddMember and RemoveMember only with the team-membership opt-in', async () => {
  const seen = vi.fn();
  const upstream = await listen((req, res) => {
    seen(req.url, req.headers);
    res.writeHead(200, { 'content-type': 'application/proto', 'set-cookie': 'ignored=1' }).end('reply');
  });
  const relayPort = await listen((req, res) => {
    if (req.url !== '/auth/session' || req.headers.authorization !== authorization) return res.writeHead(401).end();
    if (req.headers['trogonai-session'] === 'stale')
      return res.writeHead(409, { 'trogonai-session': 'mismatch' }).end();
    res.writeHead(200, { 'content-type': 'application/json' }).end('{}');
  });
  const call = client(
    await listen(
      providerConsole({
        features: new Set(['teams', 'team-membership']),
        dist,
        origin,
        relayPort,
        authMode: 'trusted-proxy',
        teamUpstream: 'http://127.0.0.1:' + upstream,
      }),
    ),
    origin,
  );
  expect(JSON.parse((await call('GET', '/api/capabilities', { authorization })).text)).toEqual({
    kind: 'DashboardFeatures',
    spec: { enabled: ['teams', 'team-membership'] },
  });
  const headers = {
    ...workflowHeaders,
    authorization,
    cookie: 'ignored=1',
    'x-tenant': 'fake',
    'x-forwarded-user': 'other',
  };
  for (const target of [...teamMembershipPaths].flatMap((path) => [path + '?x', path + '/', path + 'Other']))
    expect((await call('POST', target, headers)).status).toBe(404);
  for (const path of teamMembershipPaths) {
    expect((await call('GET', path, headers)).status).toBe(404);
    expect((await call('POST', path, workflowHeaders)).status).toBe(401);
    expect((await call('POST', path, { ...headers, origin: 'https://other.example' })).status).toBe(403);
    expect((await call('POST', path, { ...headers, 'trogonai-session': 'stale' })).status).toBe(409);
  }
  expect(seen).not.toHaveBeenCalled();
  expect((await call('POST', getTeamPath, headers, 'body')).status).toBe(200);
  for (const path of teamMembershipPaths) {
    seen.mockClear();
    const result = await call('POST', path, headers, 'body');
    expect(result).toMatchObject({ status: 200, text: 'reply' });
    expect(result.headers['cache-control']).toBe('no-store');
    expect(result.headers['set-cookie']).toBeUndefined();
    expect(seen).toHaveBeenCalledExactlyOnceWith(path, expect.objectContaining({ origin, authorization }));
    for (const key of ['cookie', 'x-tenant', 'x-forwarded-user', 'trogonai-session'])
      expect(seen.mock.calls[0][1][key]).toBeUndefined();
  }
});
