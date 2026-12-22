import { readFileSync } from 'node:fs';
import { request as httpRequest } from 'node:http';
import { request as httpsRequest } from 'node:https';
import { isAbsolute } from 'node:path';
import { pathToFileURL } from 'node:url';

import { RelayStartupError, consoleListener, relayPort } from './provider-relay.ts';

// Both Console processes listen on loopback only, so an orchestrator checks them from inside the
// container: `node src/server/healthcheck.ts console` or `... relay`.

export type HealthTarget = 'console' | 'relay';

export type HealthProbe = (
  | { readonly tls: false }
  | { readonly tls: true; readonly servername: string; readonly certFile: string }
) & {
  readonly port: number;
  readonly path: string;
  readonly host: string;
};

const defaultOrigin = 'https://localhost:8443';

export function healthProbe(target: string | undefined, env: NodeJS.ProcessEnv): HealthProbe {
  const origin = new URL(env.VITE_PROVIDER_CONSOLE_ORIGIN ?? defaultOrigin);
  if (target === 'relay') {
    // The authentication document needs no session, so it answers once the relay serves requests.
    return {
      tls: false,
      port: relayPort(env.TROGONAI_PROVIDER_RELAY_PORT, origin.origin),
      path: '/.well-known/trogonai-authentication',
      host: `127.0.0.1:${env.TROGONAI_PROVIDER_RELAY_PORT}`,
    };
  }
  if (target !== undefined && target !== 'console') {
    throw new RelayStartupError('Expected the health check target console or relay.');
  }
  // The Console answers only requests addressed to its public origin, as its proxy sends them.
  const certFile = env.TROGONAI_PROVIDER_TLS_CERT_FILE;
  if (!certFile || !isAbsolute(certFile)) {
    throw new RelayStartupError('Set TROGONAI_PROVIDER_TLS_CERT_FILE to an absolute certificate path.');
  }
  return {
    tls: true,
    certFile,
    servername: origin.hostname,
    port: consoleListener(origin.origin, env).port,
    path: '/provider-settings',
    host: origin.host,
  };
}

export function probe(check: HealthProbe, timeoutMs = 2500): Promise<boolean> {
  return new Promise((resolve) => {
    const options = {
      host: '127.0.0.1',
      port: check.port,
      method: 'GET',
      path: check.path,
      headers: { Host: check.host },
      agent: false,
      signal: AbortSignal.timeout(timeoutMs),
    } as const;
    // The mounted certificate can be a leaf without its issuing CA.
    const req = check.tls
      ? httpsRequest({
          ...options,
          servername: check.servername,
          ca: readFileSync(check.certFile),
          allowPartialTrustChain: true,
          rejectUnauthorized: true,
        })
      : httpRequest(options);
    req.once('error', () => resolve(false));
    req.once('response', (response) => {
      response.destroy();
      resolve(response.statusCode === 200);
    });
    req.end();
  });
}

async function main() {
  const target = process.argv[2] ?? process.env.TROGONAI_HEALTHCHECK_TARGET;
  try {
    process.exitCode = (await probe(healthProbe(target, process.env))) ? 0 : 1;
  } catch (error) {
    console.error(error instanceof RelayStartupError ? error.message : 'The health check could not run.');
    process.exitCode = 1;
  }
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? '').href) await main();
