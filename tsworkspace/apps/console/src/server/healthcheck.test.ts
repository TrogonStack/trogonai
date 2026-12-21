import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';

import { afterEach, describe, expect, it } from 'vitest';

import { healthProbe, probe } from './healthcheck.ts';

const deployed = {
  VITE_PROVIDER_CONSOLE_ORIGIN: 'https://console.example.com',
  TROGONAI_CONSOLE_AUTH_MODE: 'trusted-proxy',
  TROGONAI_CONSOLE_LISTEN_PORT: '8443',
  TROGONAI_PROVIDER_RELAY_PORT: '8316',
};

describe('healthProbe', () => {
  it('checks the Console listener as its public origin', () => {
    expect(healthProbe('console', deployed)).toEqual({
      tls: true,
      port: 8443,
      path: '/',
      host: 'console.example.com',
    });
    expect(healthProbe(undefined, deployed)).toEqual(healthProbe('console', deployed));
  });

  it('checks the relay on its loopback port', () => {
    expect(healthProbe('relay', deployed)).toEqual({
      tls: false,
      port: 8316,
      path: '/.well-known/trogonai-authentication',
      host: '127.0.0.1:8316',
    });
  });

  it('refuses an unknown target or a missing relay port', () => {
    expect(() => healthProbe('board', deployed)).toThrow('console or relay');
    expect(() => healthProbe('relay', { ...deployed, TROGONAI_PROVIDER_RELAY_PORT: undefined })).toThrow(
      'TROGONAI_PROVIDER_RELAY_PORT',
    );
  });
});

describe('probe', () => {
  let server: Server | undefined;

  afterEach(async () => {
    await new Promise((resolve) => server?.close(resolve) ?? resolve(undefined));
    server = undefined;
  });

  async function serve(status: number) {
    const seen: { host?: string; path?: string }[] = [];
    server = createServer((req, res) => {
      seen.push({ host: req.headers.host, path: req.url });
      res.writeHead(status).end();
    });
    await new Promise<void>((resolve) => server!.listen(0, '127.0.0.1', resolve));
    return { port: (server.address() as AddressInfo).port, seen };
  }

  it('passes when the listener answers 200 at the probed path and host', async () => {
    const { port, seen } = await serve(200);
    expect(await probe({ tls: false, port, path: '/health', host: 'console.example.com' })).toBe(true);
    expect(seen).toEqual([{ host: 'console.example.com', path: '/health' }]);
  });

  it('fails on any other answer or no listener', async () => {
    const { port } = await serve(403);
    expect(await probe({ tls: false, port, path: '/', host: 'console.example.com' })).toBe(false);
    server!.close();
    server = undefined;
    expect(await probe({ tls: false, port, path: '/', host: 'console.example.com' }, 500)).toBe(false);
  });
});
