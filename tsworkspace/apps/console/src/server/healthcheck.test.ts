import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, type Server } from 'node:http';
import { createServer as createHttpsServer } from 'node:https';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { afterEach, describe, expect, it } from 'vitest';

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
    function issue(name: string) {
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

    try {
      const { key, certFile } = issue('served.crt');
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
      expect(await check({ ...env, TROGONAI_PROVIDER_TLS_CERT_FILE: issue('other.crt').certFile })).toBe(false);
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
