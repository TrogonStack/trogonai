import { X509Certificate } from 'node:crypto';
import { once } from 'node:events';
import { resolve } from 'node:path';

import { createConsoleServer } from './console-http.ts';
import { dashboardOptions } from './dashboard-features.ts';
import { localhostTLS } from './localhost-tls.ts';
import { providerConsole } from './provider-console.ts';
import { checkProviderRelay, natsAdministrationPort, relayPort } from './provider-relay.ts';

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
    natsAdministrationPort: process.env.TROGONAI_NATS_ADMINISTRATION_PORT
      ? natsAdministrationPort(process.env.TROGONAI_NATS_ADMINISTRATION_PORT, Number(port), upstream)
      : undefined,
  });
  const tls = localhostTLS();
  const certificate = new X509Certificate(tls.cert).raw.toString('base64');
  const { server, stop } = createConsoleServer(tls, handler);
  server.on('request', (req, res) => {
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

  server.once('close', () => process.stdin.destroy());
  process.stdin.once('close', stop);
  process.stdin.resume();
  setTimeout(stop, 5 * 60_000).unref();
  process.stdout.write(JSON.stringify({ ready: true, origin, certificate }) + '\n');
}

try {
  await start();
} catch {
  console.error('Cannot start the integration Console. Check ports, relay readiness, production build and mkcert.');
  process.exitCode = 1;
}
