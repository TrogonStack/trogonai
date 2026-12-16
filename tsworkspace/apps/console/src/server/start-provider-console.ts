import { readFileSync } from 'node:fs';
import { createServer } from 'node:https';
import { isAbsolute, resolve } from 'node:path';

import { providerConsole } from './provider-console.ts';

function requiredFile(name: string) {
  const path = process.env[name];
  if (!path || !isAbsolute(path)) throw new Error('Missing file');
  return readFileSync(path);
}

function start() {
  const origin = process.env.VITE_PROVIDER_CONSOLE_ORIGIN ?? 'https://localhost:8443';
  const relay = process.env.TROGONAI_PROVIDER_RELAY_PORT;
  if (!relay || !/^[1-9]\d{0,4}$/.test(relay)) throw new Error('Missing relay port');
  const handler = providerConsole({
    dist: resolve(import.meta.dirname, '../../dist'),
    origin,
    relayPort: Number(relay),
  });
  const port = Number(new URL(origin).port || 443);
  const server = createServer(
    {
      cert: requiredFile('TROGONAI_PROVIDER_TLS_CERT_FILE'),
      key: requiredFile('TROGONAI_PROVIDER_TLS_KEY_FILE'),
    },
    handler,
  );
  server.on('error', () => {
    console.error('Could not serve Provider Settings. Check the HTTPS port and certificate.');
    process.exitCode = 1;
  });
  server.listen(port, '127.0.0.1', () => {
    console.log('Open Provider Settings at %s/provider-settings?view=personal', origin);
  });
}

try {
  start();
} catch {
  console.error(
    'Cannot start Provider Settings. Check the production build, HTTPS loopback origin, TROGONAI_PROVIDER_RELAY_PORT and absolute TROGONAI_PROVIDER_TLS_CERT_FILE and TROGONAI_PROVIDER_TLS_KEY_FILE paths.',
  );
  process.exitCode = 1;
}
