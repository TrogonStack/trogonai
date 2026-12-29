import { spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { afterEach, expect, it, vi } from 'vitest';

import { checkProviderRelay, consoleListener, natsAdministrationPort, relayPort } from './provider-relay';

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

it('uses direct sign-in by default and only allows a separate proxy listener with explicit opt-in', () => {
  const env = { TROGONAI_PROVIDER_RELAY_PORT: '8316' };
  expect(consoleListener(origin, env)).toEqual({ authMode: 'oidc', relayPort: 8316, port: 8443, host: '127.0.0.1' });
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

it('keeps the NATS Administration port optional until it is configured', () => {
  const relay = relayPort('8316', origin);
  expect(natsAdministrationPort('8317', 8443, relay)).toBe(8317);
  expect(
    consoleListener(origin, { TROGONAI_PROVIDER_RELAY_PORT: '8316', TROGONAI_NATS_ADMINISTRATION_PORT: '8317' }),
  ).toEqual({ authMode: 'oidc', relayPort: 8316, natsAdministrationPort: 8317, port: 8443, host: '127.0.0.1' });
  for (const value of [undefined, '', '0', '8316', '8443', '65536', ' 8317', '8317.0']) {
    expect(() => natsAdministrationPort(value, 8443, relay)).toThrow('TROGONAI_NATS_ADMINISTRATION_PORT');
  }
  expect(natsAdministrationPort('8444', 8443, relay)).toBe(8444);
  expect(() => natsAdministrationPort('8444', 8444, relay)).toThrow('TROGONAI_NATS_ADMINISTRATION_PORT');
  expect(
    consoleListener(origin, { TROGONAI_PROVIDER_RELAY_PORT: '8316', TROGONAI_NATS_ADMINISTRATION_PORT: '' }),
  ).toEqual({
    authMode: 'oidc',
    relayPort: 8316,
    port: 8443,
    host: '127.0.0.1',
  });
  expect(consoleListener(origin, { TROGONAI_PROVIDER_RELAY_PORT: '8316' })).toEqual({
    authMode: 'oidc',
    relayPort: 8316,
    port: 8443,
    host: '127.0.0.1',
  });
});

it('launches the relay with exactly the selected login mode and public origin', () => {
  const bin = mkdtempSync(join(tmpdir(), 'console-relay-'));
  try {
    writeFileSync(join(bin, 'trogon-provider-gateway'), '#!/bin/sh\n[ "$*" = "$EXPECTED_ARGUMENTS" ]\n', {
      mode: 0o700,
    });
    const run = (publicOrigin: string, modeArgs: string, options: Record<string, string>) =>
      spawnSync('/bin/sh', [join(import.meta.dirname, 'start-provider-relay.sh')], {
        env: {
          PATH: bin,
          OIDC_ISSUER: 'https://identity.example',
          TENANT_ACCOUNT: 'project',
          PROVIDER_OAUTH_POLICY: '/provider-policy',
          TROGONAI_PROVIDER_RELAY_PORT: '8316',
          EXPECTED_ARGUMENTS:
            'serve-provider-console --origin ' +
            publicOrigin +
            ' --issuer https://identity.example ' +
            modeArgs +
            ' --tenant project --provider-oauth /provider-policy --port 8316',
          ...options,
        },
      }).status;
    expect(run(origin, '--auth-mode direct-oidc --client-id=console', { OIDC_CLIENT_ID: 'console' })).toBe(0);
    const proxy = {
      TROGONAI_CONSOLE_AUTH_MODE: 'trusted-proxy',
      VITE_PROVIDER_CONSOLE_ORIGIN: 'https://console.example',
    };
    expect(
      run(proxy.VITE_PROVIDER_CONSOLE_ORIGIN, '--auth-mode trusted-proxy --proxy-audience=api', {
        ...proxy,
        OIDC_PROXY_AUDIENCE: 'api',
      }),
    ).toBe(0);
    expect(
      run(proxy.VITE_PROVIDER_CONSOLE_ORIGIN, '--auth-mode direct-oidc --client-id=console', {
        ...proxy,
        OIDC_CLIENT_ID: 'console',
      }),
    ).not.toBe(0);
    const mixed = { OIDC_PROXY_AUDIENCE: 'api', OIDC_CLIENT_ID: 'console' };
    expect(run(origin, '--auth-mode direct-oidc --client-id=console', mixed)).not.toBe(0);
    expect(
      run(proxy.VITE_PROVIDER_CONSOLE_ORIGIN, '--auth-mode trusted-proxy --proxy-audience=api', { ...proxy, ...mixed }),
    ).not.toBe(0);
    expect(
      run(origin, '--auth-mode direct-oidc --client-id=console', {
        TROGONAI_CONSOLE_AUTH_MODE: 'invalid',
        OIDC_CLIENT_ID: 'console',
      }),
    ).not.toBe(0);
  } finally {
    rmSync(bin, { recursive: true, force: true });
  }
});

it('launches the Console-owned NATS Administration backend when its port and access file are configured', () => {
  const bin = mkdtempSync(join(tmpdir(), 'console-nats-relay-'));
  const providerArgs = join(bin, 'provider.args');
  const natsArgs = join(bin, 'nats.args');
  try {
    writeFileSync(join(bin, 'trogon-provider-gateway'), '#!/bin/sh\nprintf \'%s\' "$*" > "$PROVIDER_ARGS"\nsleep 1\n', {
      mode: 0o700,
    });
    writeFileSync(join(bin, 'trogon-console-nats-backend'), '#!/bin/sh\nprintf \'%s\' "$*" > "$NATS_ARGS"\n', {
      mode: 0o700,
    });
    const result = spawnSync('/bin/sh', [join(import.meta.dirname, 'start-provider-relay.sh')], {
      env: {
        PATH: `${bin}:${process.env.PATH}`,
        OIDC_ISSUER: 'https://identity.example',
        OIDC_CLIENT_ID: 'console',
        TENANT_ACCOUNT: 'project',
        PROVIDER_OAUTH_POLICY: '/provider-policy',
        VITE_PROVIDER_CONSOLE_ORIGIN: 'https://localhost:9443',
        NATS_ADMINISTRATION_ACCESS: '/nats-administration.toml',
        TROGONAI_PROVIDER_RELAY_PORT: '8316',
        TROGONAI_NATS_ADMINISTRATION_PORT: '8443',
        PROVIDER_ARGS: providerArgs,
        NATS_ARGS: natsArgs,
      },
    });
    expect(result.status).toBe(0);
    expect(readFileSync(providerArgs, 'utf8')).toBe(
      'serve-provider-console --origin https://localhost:9443 --issuer https://identity.example --auth-mode direct-oidc --client-id=console --tenant project --provider-oauth /provider-policy --port 8316',
    );
    expect(readFileSync(natsArgs, 'utf8')).toBe(
      'serve-nats-administration --origin https://localhost:9443 --tenant project --relay-port 8316 --port 8443 --access /nats-administration.toml',
    );
  } finally {
    rmSync(bin, { recursive: true, force: true });
  }
});

it('keeps the provider relay running when the optional NATS backend exits', () => {
  const bin = mkdtempSync(join(tmpdir(), 'console-nats-relay-failure-'));
  const providerKilled = join(bin, 'provider-killed');
  try {
    writeFileSync(
      join(bin, 'trogon-provider-gateway'),
      `#!/bin/sh\ntrap 'touch "${providerKilled}"; exit 99' TERM\nsleep 0.2\n`,
      { mode: 0o700 },
    );
    writeFileSync(join(bin, 'trogon-console-nats-backend'), '#!/bin/sh\nexit 17\n', { mode: 0o700 });
    const result = spawnSync('/bin/sh', [join(import.meta.dirname, 'start-provider-relay.sh')], {
      env: {
        PATH: `${bin}:${process.env.PATH}`,
        OIDC_ISSUER: 'https://identity.example',
        OIDC_CLIENT_ID: 'console',
        TENANT_ACCOUNT: 'project',
        PROVIDER_OAUTH_POLICY: '/provider-policy',
        NATS_ADMINISTRATION_ACCESS: '/nats-administration.toml',
        TROGONAI_PROVIDER_RELAY_PORT: '8316',
        TROGONAI_NATS_ADMINISTRATION_PORT: '8317',
      },
    });
    expect(result.status).toBe(0);
    expect(() => readFileSync(providerKilled)).toThrow();
  } finally {
    rmSync(bin, { recursive: true, force: true });
  }
});
