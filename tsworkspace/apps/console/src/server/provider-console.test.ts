import { once } from 'node:events';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, request, type OutgoingHttpHeaders, type RequestListener } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { afterEach, beforeEach, expect, it, vi } from 'vitest';

import { providerConsole } from './provider-console';

const origin = 'https://localhost:8443';
const servers = new Set<ReturnType<typeof createServer>>();
let dist: string;

beforeEach(() => {
  dist = mkdtempSync(join(tmpdir(), 'console-test-'));
  mkdirSync(join(dist, 'assets'));
  writeFileSync(join(dist, 'index.html'), '<main>Settings</main>');
  writeFileSync(join(dist, 'assets', 'index-test.js'), 'export {}');
  writeFileSync(join(dist, 'assets', 'demo-test.js'), 'export {}');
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
  const relayPort = await listen(relay);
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

it('serves only Provider Settings and production assets on the configured host', async () => {
  const relay = vi.fn();
  const call = await fixture(relay);
  for (const path of ['/provider-settings?view=personal', '/provider-settings/']) {
    const result = await call('GET', path);
    expect(result.status).toBe(200);
    expect(result.headers['referrer-policy']).toBe('same-origin');
    expect(result.text).toBe('<main>Settings</main>');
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
  for (const action of ['connect', 'reconnect', 'status', 'disconnect']) {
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
