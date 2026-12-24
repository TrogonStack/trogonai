import { once } from 'node:events';
import { createServer, type RequestListener } from 'node:http';

import { afterEach, expect, it, vi } from 'vitest';

import { gatewayPath, gatewayProbe } from './llm-gateway';
import { fixture, origin, session } from './testing/local-backend';

const servers = new Set<ReturnType<typeof createServer>>();

async function listen(handler: RequestListener) {
  const server = createServer(handler).listen(0, '127.0.0.1');
  servers.add(server);
  await once(server, 'listening');
  const address = server.address();
  if (!address || typeof address === 'string') throw new Error('Expected an IPv4 listener');
  return { port: address.port, origin: `http://127.0.0.1:${address.port}`, server };
}

afterEach(() => {
  for (const server of servers) {
    server.close();
    server.closeAllConnections();
  }
  servers.clear();
});

async function dashboard(port: number) {
  const { send } = await fixture(
    ({ cookie, path }, res) => {
      if (cookie !== session || path !== '/auth/session') return res.writeHead(401).end();
      res.writeHead(204, { 'x-trogonai-session-seconds': '300' }).end();
    },
    origin,
    '172.16.0.1',
    String(port),
  );
  return (overrides: Parameters<typeof send>[1] = {}, path = gatewayPath) =>
    send(path, { method: 'GET', cookie: session, ...overrides });
}

it('checks only the local gateway hello endpoint and returns an uncached summary', async () => {
  const received = vi.fn();
  const { port } = await listen((req, res) => {
    received(req.method, req.url, req.headers);
    res.writeHead(204, { 'x-ignored': 'ignored' }).end();
  });

  const check = await dashboard(port);
  const response = await check();
  expect(response.status).toBe(200);
  expect(response.headers['cache-control']).toBe('no-store');
  expect(response.headers['x-ignored']).toBeUndefined();
  expect(response.data).toEqual({ port, status: 'reachable' });
  expect(received).toHaveBeenCalledExactlyOnceWith('HEAD', '/api/hello', {
    host: `127.0.0.1:${port}`,
    connection: 'close',
  });
});

it.each([200, 302, 500])('reports HTTP %i as unexpected without following redirects', async (code) => {
  const received = vi.fn();
  const { port } = await listen((req, res) => {
    received(req.url);
    res.writeHead(code, { Location: '/other' }).end();
  });
  const check = await dashboard(port);
  expect((await check()).data).toEqual({ port, status: 'unexpected' });
  expect(received).toHaveBeenCalledExactlyOnceWith('/api/hello');
});

it('reports unavailable when the listener stops or fails to respond', async () => {
  const { server, port } = await listen(() => {});
  const check = await dashboard(port);
  expect((await check()).data).toEqual({ port, status: 'unreachable' });
  server.close();
  expect((await check()).data).toEqual({ port, status: 'unreachable' });
});

it('rejects signed-out, cross-origin, query and mutation requests without touching the listener', async () => {
  const received = vi.fn();
  const { port } = await listen((_req, res) => {
    received();
    res.writeHead(204).end();
  });
  const check = await dashboard(port);
  expect((await check({ cookie: undefined })).status).toBe(401);
  expect((await check({ cookie: session.replaceAll('sss', 'aaa') })).status).toBe(401);
  expect((await check({ origin: 'http://localhost:3018' })).status).toBe(403);
  expect((await check({ site: 'cross-site' })).status).toBe(403);
  expect((await check({}, gatewayPath + '?port=8219')).status).toBe(400);
  expect((await check({ method: 'POST' })).status).toBe(405);
  expect((await check({}, gatewayPath + '/other')).status).toBe(404);
  expect(received).not.toHaveBeenCalled();
});

it.each(['', '0', '65536', ' 8319', '8319.0', '1e3', '8319/other'])('rejects invalid port %j', (port) => {
  expect(() => gatewayProbe(port)).toThrow('TROGONAI_LLM_GATEWAY_PORT');
});
