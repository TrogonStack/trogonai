import { once } from 'node:events';
import { createServer, get, type RequestListener } from 'node:http';

import { afterEach, expect, it, vi } from 'vitest';

import { gatewayStatus } from './llm-gateway';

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
  const middleware = gatewayStatus(String(port));
  const { origin } = await listen((req, res) => middleware(req, res, () => res.writeHead(404).end()));
  return `${origin}/__console/llm-gateway`;
}

it('checks only the local gateway hello endpoint and returns an uncached summary', async () => {
  const received = vi.fn();
  const { port } = await listen((req, res) => {
    received(req.method, req.url, req.headers);
    res.writeHead(204, { 'x-ignored': 'ignored' }).end();
  });

  const url = await dashboard(port);
  const response = await fetch(url, {
    headers: { Origin: new URL(url).origin, 'x-client-only': 'ignored' },
  });
  expect(response.status).toBe(200);
  expect(response.headers.get('cache-control')).toBe('no-store');
  expect(response.headers.has('x-ignored')).toBe(false);
  expect(await response.json()).toEqual({ port, status: 'reachable' });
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
  const response = await fetch(await dashboard(port));
  expect(await response.json()).toEqual({ port, status: 'unexpected' });
  expect(received).toHaveBeenCalledExactlyOnceWith('/api/hello');
});

it('reports unavailable when the listener stops or fails to respond', async () => {
  const { server, port } = await listen(() => {});
  const url = await dashboard(port);
  expect(await (await fetch(url)).json()).toEqual({ port, status: 'unreachable' });
  server.close();
  expect(await (await fetch(url)).json()).toEqual({ port, status: 'unreachable' });
});

it('rejects cross-origin, query and mutation requests without touching the listener', async () => {
  const received = vi.fn();
  const { port } = await listen((_req, res) => {
    received();
    res.writeHead(204).end();
  });
  const url = await dashboard(port);
  const [response] = await once(get(url, { headers: { Host: 'other.test' } }), 'response');
  response.resume();
  expect(response.statusCode).toBe(403);
  expect((await fetch(url, { headers: { Origin: 'http://localhost:3018' } })).status).toBe(403);
  expect((await fetch(url, { headers: { 'Sec-Fetch-Site': 'cross-site' } })).status).toBe(403);
  expect((await fetch(`${url}?port=8219`)).status).toBe(400);
  expect((await fetch(url, { method: 'POST' })).status).toBe(405);
  expect((await fetch(`${url}/other`)).status).toBe(404);
  expect(received).not.toHaveBeenCalled();
});

it.each(['', '0', '65536', ' 8319', '8319.0', '1e3', '8319/other'])('rejects invalid port %j', (port) => {
  expect(() => gatewayStatus(port)).toThrow('TROGONAI_LLM_GATEWAY_PORT');
});
