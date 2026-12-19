import { once } from 'node:events';
import { createServer } from 'node:http';

import { afterEach, expect, it, vi } from 'vitest';

import { checkProviderRelay, relayPort } from './provider-relay';

const origin = 'https://localhost:8443';
const servers = new Set<ReturnType<typeof createServer>>();

afterEach(() => {
  for (const server of servers) {
    server.close();
    server.closeAllConnections();
  }
  servers.clear();
});

async function fixture(status: number, headers: Record<string, string>) {
  const seen = vi.fn();
  const server = createServer((request, response) => {
    seen(request.method, request.url, request.headers);
    response.writeHead(status, headers).end();
  }).listen(0, '127.0.0.1');
  servers.add(server);
  await once(server, 'listening');
  const address = server.address();
  if (!address || typeof address === 'string') throw new Error('Expected a loopback server');
  return { server, port: address.port, seen };
}

const privateHeaders = { 'cache-control': 'no-store', 'referrer-policy': 'no-referrer' };

it.each([undefined, '', '0', '65536', ' 8316', '8443', '8316.0', '1e3', '8316/other'])(
  'requires an explicit, distinct managed relay port (%s)',
  (value) => {
    expect(() => relayPort(value, origin)).toThrow('TROGONAI_PROVIDER_RELAY_PORT');
  },
);

it('checks provider policy readiness on the private Rust relay route without starting login', async () => {
  const { port, seen } = await fixture(204, privateHeaders);
  await checkProviderRelay(relayPort(String(port), origin), origin);
  expect(seen).toHaveBeenCalledExactlyOnceWith('POST', '/internal/provider-ready', {
    accept: 'application/json',
    origin,
    host: '127.0.0.1:' + port,
    connection: 'close',
    'content-length': '0',
  });
});

it.each([200, 302, 401, 403, 404, 503])('rejects unexpected status %i and never follows a redirect', async (status) => {
  const { port, seen } = await fixture(status, { ...privateHeaders, location: '/auth/login' });
  await expect(checkProviderRelay(port, origin)).rejects.toThrow('serve:relay');
  expect(seen).toHaveBeenCalledOnce();
});

it('rejects an unrelated 204 or a stopped listener without falling back to local OAuth', async () => {
  const { server, port } = await fixture(204, {});
  await expect(checkProviderRelay(port, origin)).rejects.toThrow('serve:relay');
  server.close();
  await once(server, 'close');
  await expect(checkProviderRelay(port, origin)).rejects.toThrow('serve:relay');
});
