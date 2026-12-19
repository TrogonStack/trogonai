import { once } from 'node:events';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, request, type OutgoingHttpHeaders, type RequestListener } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { afterEach, beforeEach, expect, it, vi } from 'vitest';

import { matchesProviderPage, providerConsole } from './provider-console';

const origin = 'https://localhost:8443';
const servers = new Set<ReturnType<typeof createServer>>();
let dist: string;

beforeEach(() => {
  dist = mkdtempSync(join(tmpdir(), 'console-test-'));
  mkdirSync(join(dist, 'assets'));
  writeFileSync(join(dist, 'index.html'), '<head></head><main>Settings</main>');
  writeFileSync(join(dist, 'assets', 'index-test.js'), 'export {}');
  writeFileSync(join(dist, 'assets', 'demo-test.js'), 'export {}');
  writeFileSync(join(dist, 'assets', 'settings-test.js'), 'export {}');
  mkdirSync(join(dist, '.vite'));
  writeFileSync(
    join(dist, '.vite', 'manifest.json'),
    JSON.stringify({
      'index.html': { file: 'assets/index-test.js' },
      'src/features/provider-settings/provider-settings.tsx': { file: 'assets/settings-test.js' },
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

async function consoleClient(relayPort: number) {
  const port = await listen(providerConsole({ dist, origin, relayPort }));
  return async (method: string, path: string, headers: OutgoingHttpHeaders = {}, body = '') => {
    const req = request({ host: '127.0.0.1', port, method, path, headers: { host: 'localhost:8443', ...headers } });
    req.end(body);
    const [reply] = await once(req, 'response');
    let text = '';
    for await (const part of reply) text += part;
    return { status: reply.statusCode, headers: reply.headers, text };
  };
}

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
  ]) {
    expect((await call('GET', path)).status).toBe(404);
  }
  expect(relay).not.toHaveBeenCalled();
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
  expect(seen).toHaveBeenCalledExactlyOnceWith('POST', '/auth/login', origin, 'lang=en', undefined);
  for (const path of ['/auth/callback?error=access_denied', '/auth/provider/callback?error=access_denied&test=a%2Bb']) {
    expect((await call('GET', path, { cookie: 'lang=en' })).status).toBe(303);
    expect(seen).toHaveBeenLastCalledWith('GET', path, undefined, 'lang=en', undefined);
  }
});

it('requests the public provider origin from the signed-in status endpoint', async () => {
  const call = await fixture((req, res) => {
    res.writeHead(req.headers.accept === 'application/json' ? 200 : 406).end();
  });
  expect((await call('POST', '/auth/provider/status', { origin, accept: 'application/json' })).status).toBe(200);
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
    expect(() => providerConsole({ dist, origin: url, relayPort: 8081 })).toThrow();
  }
  for (const relayPort of [0, 8443, 65536, 2.5]) {
    expect(() => providerConsole({ dist, origin, relayPort })).toThrow();
  }
});

it('requires a single explicit backend for the server, page and Chrome launcher', () => {
  const localOAuth = { handle: vi.fn(), session: vi.fn() };
  expect(() => providerConsole({ dist, origin, relayPort: 8316, localOAuth })).toThrow();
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
    expect(() => providerConsole({ dist, origin, relayPort: 8316 })).toThrow();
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
  const relayPort = await listen((req, res) => {
    paths.push(req.url!);
    if (req.headers.cookie !== 'browser=first') return res.writeHead(401).end();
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
  const browser = { origin, cookie: 'browser=first' };
  const status = '/auth/provider/status';
  expect((await first('POST', status, browser)).text).toBe('active');
  const second = await consoleClient(relayPort);
  expect((await second('POST', status, browser)).text).toBe('active');
  expect((await second('POST', status, { origin, cookie: 'browser=other' })).status).toBe(401);
  expect((await second('POST', status, { origin })).status).toBe(401);
  expect((await second('POST', '/auth/provider/disconnect', browser)).status).toBe(204);
  expect((await first('POST', status, browser)).text).toBe('disconnected');
  expect(paths).toEqual([status, status, status, status, '/auth/provider/disconnect', status]);
});

it('only trusts the configured Docker gateway as an added local peer and still verifies host and origin', async () => {
  const gateway = '172.16.0.1';
  const handle: RequestListener = (_, res) => res.writeHead(204).end();
  const localOAuth = { handle, session: vi.fn() };
  const submit = async (peer: string, bridge?: string, change?: OutgoingHttpHeaders) => {
    const handler = providerConsole({ dist, origin, localOAuth, gateway: bridge });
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
