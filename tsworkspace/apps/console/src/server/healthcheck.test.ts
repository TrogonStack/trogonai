import { execFileSync } from 'node:child_process';
import { once } from 'node:events';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, type Server } from 'node:http';
import { connect } from 'node:http2';
import { createServer as createHttpsServer, request } from 'node:https';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { afterEach, describe, expect, it, onTestFinished } from 'vitest';

import { createConsoleServer } from './console-http.ts';
import { healthProbe, probe } from './healthcheck.ts';
import { providerConsole } from './provider-console.ts';

const deployed = {
  VITE_PROVIDER_CONSOLE_ORIGIN: 'https://console.example.com',
  TROGONAI_PROVIDER_TLS_CERT_FILE: '/var/run/console/tls/tls.crt',
  TROGONAI_CONSOLE_AUTH_MODE: 'trusted-proxy',
  TROGONAI_CONSOLE_LISTEN_PORT: '8443',
  TROGONAI_PROVIDER_RELAY_PORT: '8316',
};

describe('healthProbe', () => {
  it('checks the Console listener as its public origin', () => {
    expect(healthProbe('console', deployed)).toEqual({
      tls: true,
      certFile: deployed.TROGONAI_PROVIDER_TLS_CERT_FILE,
      servername: 'console.example.com',
      port: 8443,
      path: '/-/liveness',
      host: 'console.example.com',
    });
    expect(healthProbe(undefined, deployed)).toEqual(healthProbe('console', deployed));
    expect(healthProbe('console', { ...deployed, TROGONAI_CONSOLE_AUTH_MODE: 'direct-oidc' })).toEqual(
      healthProbe('console', deployed),
    );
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

function issue(dir: string, name: string, ca = false) {
  const certFile = join(dir, name);
  const key = execFileSync(
    'openssl',
    [
      'req',
      '-x509',
      '-newkey',
      'ec',
      '-pkeyopt',
      'ec_paramgen_curve:P-256',
      '-nodes',
      '-subj',
      '/CN=console.example.com',
      '-addext',
      'subjectAltName=DNS:console.example.com',
      ...(ca ? ['-addext', 'basicConstraints=critical,CA:TRUE'] : []),
      '-keyout',
      // macOS LibreSSL treats "-" as a filename. Keep the key in the stdout pipe.
      process.platform === 'darwin' ? '/dev/stdout' : '-',
      '-out',
      certFile,
    ],
    { cwd: dir, stdio: ['ignore', 'pipe', 'ignore'] },
  );
  return { key, certFile };
}

function dashboard(dir: string) {
  mkdirSync(join(dir, 'assets'));
  mkdirSync(join(dir, '.vite'));
  writeFileSync(join(dir, 'index.html'), '<head></head>');
  writeFileSync(
    join(dir, '.vite', 'manifest.json'),
    JSON.stringify({
      'index.html': { file: 'assets/index.js' },
      'src/board-console.tsx': { file: 'assets/board-console.js' },
      'src/demo.tsx': { file: 'assets/demo.js' },
      'src/features/provider-settings/provider-settings.tsx': { file: 'assets/settings.js' },
    }),
  );
}

it('requires an authenticated proxy for HTTP, HTTP/2 and upgrades even on loopback, while probes remain usable', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'console-proxy-'));
  onTestFinished(() => rmSync(dir, { recursive: true, force: true }));
  dashboard(dir);
  const origin = deployed.VITE_PROVIDER_CONSOLE_ORIGIN;
  const servername = new URL(origin).hostname;
  const { key, certFile } = issue(dir, 'server.crt');
  const trusted = issue(dir, 'trusted.crt', true);
  const other = issue(dir, 'untrusted.crt', true);
  const app = (proxyCAFile: string) =>
    providerConsole({
      features: new Set(['provider-settings']),
      dist: dir,
      origin,
      relayPort: 8316,
      authMode: 'trusted-proxy',
      proxyCAFile,
    });
  const cert = readFileSync(certFile);
  expect(() => createConsoleServer({ key, cert }, app(join(dir, 'missing.crt')))).toThrow();
  const handler = app(trusted.certFile);
  const { server } = createConsoleServer({ key, cert }, handler);
  onTestFinished(() => {
    server.close();
  });
  server.on('upgrade', handler.upgrade);
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const { port } = server.address() as AddressInfo;
  expect(
    await probe(
      healthProbe('console', {
        ...deployed,
        TROGONAI_CONSOLE_LISTEN_PORT: String(port),
        TROGONAI_PROVIDER_TLS_CERT_FILE: certFile,
        TROGONAI_CONSOLE_PROXY_CA_FILE: trusted.certFile,
      }),
    ),
  ).toBe(true);

  for (const client of [undefined, other, trusted]) {
    const clientTLS = {
      servername,
      ca: cert,
      ...(client && { key: client.key, cert: readFileSync(client.certFile) }),
    };
    const expected = client === trusted ? 200 : 403;
    const path = '/provider-settings';
    const call = async (upgrade = false) => {
      const req = request({
        ...clientTLS,
        host: '127.0.0.1',
        port,
        agent: false,
        path: upgrade ? '/v1/ws' : path,
        headers: {
          host: servername,
          origin,
          'x-forwarded-for': '127.0.0.1',
          ...(upgrade && { connection: 'Upgrade', upgrade: 'websocket' }),
        },
      });
      req.end();
      const [reply] = await once(req, 'response');
      reply.resume();
      return reply.statusCode;
    };
    expect(await call()).toBe(expected);
    expect(await call(true)).toBe(client === trusted ? 404 : 403);
    const peer = connect('https://127.0.0.1:' + port, clientTLS);
    try {
      const req = peer.request({ ':authority': servername, ':path': path });
      req.end();
      const [reply] = await once(req, 'response');
      expect(reply[':status']).toBe(expected);
    } finally {
      peer.destroy();
    }
  }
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

  it.each([
    ['no modules', []],
    ['only Board', ['board']],
    ['Provider Settings and Board', ['provider-settings', 'board']],
  ] as const)('checks the trusted proxy certificate and hostname with %s enabled', async (_, enabled) => {
    const dir = mkdtempSync(join(tmpdir(), 'console-probe-'));
    try {
      const { key, certFile } = issue(dir, 'served.crt');
      dashboard(dir);
      const handler = providerConsole({
        features: new Set(enabled),
        dist: dir,
        origin: deployed.VITE_PROVIDER_CONSOLE_ORIGIN,
        relayPort: Number(deployed.TROGONAI_PROVIDER_RELAY_PORT),
        authMode: 'trusted-proxy',
        boardUpstream: new URL('http://127.0.0.1:1'),
      });
      server = createHttpsServer({ key, cert: readFileSync(certFile) }, handler);
      await new Promise<void>((resolve) => server!.listen(0, '127.0.0.1', resolve));
      const env = {
        ...deployed,
        TROGONAI_CONSOLE_LISTEN_PORT: String((server.address() as AddressInfo).port),
        TROGONAI_PROVIDER_TLS_CERT_FILE: certFile,
      };
      const check = (settings: NodeJS.ProcessEnv) => probe(healthProbe('console', settings));
      expect(await check(env)).toBe(true);
      expect(await check({ ...env, TROGONAI_PROVIDER_TLS_CERT_FILE: issue(dir, 'other.crt').certFile })).toBe(false);
      const target = healthProbe('console', env);
      if (!target.tls) throw new Error('Expected an HTTPS Console probe');
      expect(await probe({ ...target, servername: 'wrong.example.com' })).toBe(false);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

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
