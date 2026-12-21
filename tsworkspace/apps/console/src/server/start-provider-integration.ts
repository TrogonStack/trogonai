import { X509Certificate } from 'node:crypto';
import { once } from 'node:events';
import { createServer } from 'node:https';
import { resolve } from 'node:path';

import { dashboardOptions } from './dashboard-features.ts';
import { localhostTLS } from './localhost-tls.ts';
import { providerConsole } from './provider-console.ts';
import { checkProviderRelay, relayPort } from './provider-relay.ts';

async function start() {
  const [relay, port, ...args] = process.argv.slice(2);
  const { features } = dashboardOptions(args);
  if (!/^[1-9]\d{0,4}$/.test(port) || Number(port) > 65535) {
    throw new Error('Expected relay and HTTPS ports.');
  }
  const origin = new URL('https://localhost:' + port).origin;
  const upstream = relayPort(relay, origin);
  await checkProviderRelay(upstream, origin);
  const handler = providerConsole({
    features,
    dist: process.env.TROGONAI_CONSOLE_TEST_DIST ?? resolve(import.meta.dirname, '../../dist'),
    origin,
    relayPort: upstream,
  });
  const tls = localhostTLS();
  const certificate = new X509Certificate(tls.cert).raw.toString('base64');
  const server = createServer(tls, (req, res) => {
    handler(req, res);
    // Allow this one local form to send its Origin. Provider redirects and
    // receipts retain the proxy's no-referrer policy.
    if (!res.headersSent && req.method === 'GET' && req.url === '/auth/provider/callback?local-consent') {
      res.setHeader('Referrer-Policy', 'same-origin');
      res.setHeader(
        'Content-Security-Policy',
        "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'",
      );
    }
  });
  server.listen(Number(port), '127.0.0.1');
  await once(server, 'listening');

  const stop = () => {
    server.close();
    server.closeIdleConnections();
    process.stdin.destroy();
  };
  process.stdin.once('close', stop);
  process.stdin.resume();
  process.once('SIGTERM', stop);
  process.once('SIGINT', stop);
  setTimeout(stop, 5 * 60_000).unref();
  process.stdout.write(JSON.stringify({ ready: true, origin, certificate }) + '\n');
}

try {
  await start();
} catch {
  console.error('Cannot start the integration Console. Check ports, relay readiness, production build and mkcert.');
  process.exitCode = 1;
}
