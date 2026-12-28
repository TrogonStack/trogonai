import { spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { afterEach, expect, it, vi } from 'vitest';

import { checkProviderRelay, consoleListener, relayPort } from './provider-relay';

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

it('keeps local sign-in and the trusted-proxy listener on loopback', () => {
  const env = { TROGONAI_PROVIDER_RELAY_PORT: '8316' };
  expect(consoleListener(origin, env)).toEqual({ authMode: 'oidc', relayPort: 8316, port: 8443, host: '127.0.0.1' });
  expect(consoleListener(origin, { ...env, TROGONAI_CONSOLE_AUTH_MODE: 'oidc' })).toEqual(consoleListener(origin, env));
  expect(() => consoleListener('https://console.example', env)).toThrow('loopback');
  for (const mode of ['', 'proxy', 'OIDC', 'trusted-proxy ']) {
    expect(() => consoleListener(origin, { ...env, TROGONAI_CONSOLE_AUTH_MODE: mode })).toThrow(
      'TROGONAI_CONSOLE_AUTH_MODE',
    );
  }
  expect(() => consoleListener(origin, { ...env, TROGONAI_CONSOLE_LISTEN_PORT: '8444' })).toThrow(
    'TROGONAI_CONSOLE_LISTEN_PORT',
  );
  const proxy = { ...env, TROGONAI_CONSOLE_AUTH_MODE: 'trusted-proxy' };
  expect(consoleListener('https://console.example', { ...proxy, TROGONAI_CONSOLE_LISTEN_PORT: '8444' })).toEqual({
    authMode: 'trusted-proxy',
    relayPort: 8316,
    port: 8444,
    host: '127.0.0.1',
  });
  for (const port of ['', '0', '8444.0', ' 8444', '8316', '65536']) {
    expect(() => consoleListener(origin, { ...proxy, TROGONAI_CONSOLE_LISTEN_PORT: port })).toThrow(
      'TROGONAI_CONSOLE_LISTEN_PORT',
    );
  }
});

it.each(['direct-oidc', 'trusted-proxy'])('requires a public HTTPS origin and separate port for hosted %s', (mode) => {
  const proxyCAFile = mode === 'trusted-proxy' ? '/var/run/console/proxy/ca.crt' : undefined;
  const hosted = {
    TROGONAI_CONSOLE_AUTH_MODE: mode,
    TROGONAI_CONSOLE_PROXY_CA_FILE: proxyCAFile,
    TROGONAI_PROVIDER_RELAY_PORT: '8316',
    TROGONAI_CONSOLE_LISTEN_PORT: '8443',
  };
  const publicOrigin = 'https://console.example';
  expect(consoleListener(publicOrigin, hosted)).toEqual({
    authMode: mode,
    proxyCAFile,
    relayPort: 8316,
    port: 8443,
    host: '0.0.0.0',
  });
  expect(() => consoleListener(publicOrigin, { ...hosted, TROGONAI_SANDBOX_API_KEY_FILE: '/sandbox/key' })).toThrow(
    'TROGONAI_SANDBOX_API_KEY_FILE',
  );
  for (const value of [
    origin,
    'https://console',
    'https://example.localhost',
    'https://localhost.',
    'https://127.0.0.1',
    'https://127.0.0.2',
    'https://[::1]',
    'https://0.0.0.0',
    'http://console.example',
    'https://user@console.example',
    publicOrigin + ':0',
    publicOrigin + '/',
    publicOrigin + '?query',
  ]) {
    expect(() => consoleListener(value, hosted)).toThrow();
  }
  for (const port of [undefined, '', '0', '443', ' 8444', '8444.0', '8316', '65536']) {
    expect(() => consoleListener(publicOrigin, { ...hosted, TROGONAI_CONSOLE_LISTEN_PORT: port })).toThrow(
      'TROGONAI_CONSOLE_LISTEN_PORT',
    );
  }
});

it('only accepts an explicit absolute proxy CA path in trusted proxy mode', () => {
  for (const [mode, path] of [
    ['trusted-proxy', ''],
    ['trusted-proxy', 'relative.crt'],
    ['oidc', '/ca.crt'],
    ['direct-oidc', '/ca.crt'],
  ]) {
    expect(() =>
      consoleListener('https://console.example', {
        TROGONAI_CONSOLE_AUTH_MODE: mode,
        TROGONAI_PROVIDER_RELAY_PORT: '8316',
        TROGONAI_CONSOLE_LISTEN_PORT: '8443',
        TROGONAI_CONSOLE_PROXY_CA_FILE: path,
      }),
    ).toThrow('TROGONAI_CONSOLE_PROXY_CA_FILE');
  }
});

it('launches the relay with exactly the selected login mode and public origin', () => {
  const bin = mkdtempSync(join(tmpdir(), 'console-relay-'));
  const received = join(bin, 'arguments');
  try {
    writeFileSync(join(bin, 'trogon-provider-gateway'), `#!/bin/sh\nprintf '%s\\n' "$@" > '${received}'\n`, {
      mode: 0o700,
    });
    const launch = (options: NodeJS.ProcessEnv, ...args: string[]) => {
      rmSync(received, { force: true });
      const { status } = spawnSync('/bin/sh', [join(import.meta.dirname, 'start-provider-relay.sh'), ...args], {
        env: {
          PATH: bin,
          OIDC_ISSUER: 'https://identity.example',
          TENANT_ACCOUNT: 'project',
          PROVIDER_OAUTH_POLICY: '/provider-policy',
          TROGONAI_PROVIDER_RELAY_PORT: '8316',
          ...options,
        },
      });
      return {
        started: status === 0,
        args: existsSync(received) ? readFileSync(received, 'utf8').trimEnd().split('\n') : undefined,
      };
    };
    const launched = (publicOrigin: string, ...args: string[]) => ({
      started: true,
      args: [
        'serve-provider-console',
        '--origin',
        publicOrigin,
        '--issuer',
        'https://identity.example',
        '--auth-mode',
        ...args,
        '--tenant',
        'project',
        '--provider-oauth',
        '/provider-policy',
        '--port',
        '8316',
      ],
    });
    const proxy = {
      TROGONAI_CONSOLE_AUTH_MODE: 'trusted-proxy',
      VITE_PROVIDER_CONSOLE_ORIGIN: 'https://console.example',
      OIDC_PROXY_AUDIENCE: 'api',
    };
    const hosted = {
      TROGONAI_CONSOLE_AUTH_MODE: 'direct-oidc',
      VITE_PROVIDER_CONSOLE_ORIGIN: 'https://console.example',
      OIDC_CLIENT_ID: 'console',
    };
    const direct = ['direct-oidc', '--client-id=console'];
    expect(launch({ OIDC_CLIENT_ID: 'console' })).toEqual(launched(origin, ...direct));
    expect(launch(hosted)).toEqual(launched(hosted.VITE_PROVIDER_CONSOLE_ORIGIN, ...direct));
    expect(launch({ ...hosted, PROVIDER_OAUTH_POLICY: undefined }).args).toEqual(
      launched(hosted.VITE_PROVIDER_CONSOLE_ORIGIN, ...direct).args.filter(
        (argument) => !['--provider-oauth', '/provider-policy'].includes(argument),
      ),
    );
    const claim = 'https://identity.example/groups=Console users=admin';
    expect(launch({ ...hosted, OIDC_REQUIRED_CLAIM: claim, OIDC_REQUIRE_VERIFIED_EMAIL: 'true' })).toEqual(
      launched(hosted.VITE_PROVIDER_CONSOLE_ORIGIN, ...direct, '--require-claim=' + claim, '--require-verified-email'),
    );
    const rules = ['--require-claim', 'groups=Console users', '--require-claim=amr=otp'];
    expect(launch({ ...hosted, OIDC_REQUIRED_CLAIM: claim }, ...rules)).toEqual(
      launched(hosted.VITE_PROVIDER_CONSOLE_ORIGIN, ...direct, ...rules, '--require-claim=' + claim),
    );
    expect(launch(proxy)).toEqual(
      launched(proxy.VITE_PROVIDER_CONSOLE_ORIGIN, 'trusted-proxy', '--proxy-audience=api'),
    );
    const mixed = { OIDC_PROXY_AUDIENCE: 'api', OIDC_CLIENT_ID: 'console' };
    for (const rejected of [
      { OIDC_CLIENT_ID: 'console', PROVIDER_OAUTH_POLICY: undefined },
      { ...hosted, PROVIDER_OAUTH_POLICY: 'relative' },
      { ...hosted, OIDC_REQUIRED_CLAIM: '' },
      { ...hosted, OIDC_REQUIRE_VERIFIED_EMAIL: '' },
      { ...hosted, OIDC_REQUIRE_VERIFIED_EMAIL: 'yes' },
      { ...proxy, OIDC_REQUIRED_CLAIM: claim },
      { ...proxy, OIDC_REQUIRE_VERIFIED_EMAIL: 'true' },
      { ...proxy, OIDC_PROXY_AUDIENCE: undefined },
      { ...proxy, OIDC_CLIENT_ID: 'console' },
      mixed,
      { ...proxy, ...mixed },
      { TROGONAI_CONSOLE_AUTH_MODE: 'invalid', OIDC_CLIENT_ID: 'console' },
      { TROGONAI_CONSOLE_AUTH_MODE: 'jwt-only', OIDC_PROXY_AUDIENCE: 'api' },
    ]) {
      expect(launch(rejected)).toEqual({ started: false, args: undefined });
    }
  } finally {
    rmSync(bin, { recursive: true, force: true });
  }
});
