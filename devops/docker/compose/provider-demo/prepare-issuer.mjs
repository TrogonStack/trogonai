import { execFileSync, spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

export { issuerURL } from './realm.mjs';

function setup(input) {
  return execFileSync(
    'docker',
    ['compose', '-f', join(import.meta.dirname, 'compose.yaml'), 'run', '--rm', '--no-deps', '-T', 'issuer-setup'],
    { input, stdio: ['pipe', 'pipe', 'inherit'], encoding: 'utf8' },
  );
}

export function prepareIssuer() {
  const ca = readFileSync(join(execFileSync('mkcert', ['-CAROOT'], { encoding: 'utf8' }).trim(), 'rootCA.pem'), 'utf8');
  const pair = spawnSync('mkcert', ['-cert-file', '/dev/fd/1', '-key-file', '/dev/fd/3', 'login.localhost'], {
    stdio: ['ignore', 'pipe', 'ignore', 'pipe'],
  });
  if (pair.status !== 0 || !pair.output[3]) throw new Error();
  try {
    const input = Buffer.from(JSON.stringify({ ca, cert: pair.stdout.toString(), key: pair.output[3].toString() }));
    try {
      setup(input);
    } finally {
      input.fill(0);
    }
  } finally {
    pair.output[3].fill(0);
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    prepareIssuer();
  } catch {
    console.error('Cannot prepare Keycloak TLS. Check Docker and mkcert.');
    process.exitCode = 1;
  }
}
