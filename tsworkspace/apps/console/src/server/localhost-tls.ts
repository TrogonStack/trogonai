import { execFileSync, spawnSync } from 'node:child_process';
import { existsSync } from 'node:fs';
import { join } from 'node:path';

export function localhostTLS() {
  const root = execFileSync('mkcert', ['-CAROOT'], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }).trim();
  if (!existsSync(join(root, 'rootCA.pem')) || !existsSync(join(root, 'rootCA-key.pem'))) {
    throw new Error('Missing development CA');
  }
  // Node's stdio pipes are socket pairs, which Linux cannot reopen by path, so
  // the shell gives mkcert a real pipe and the leaf key never goes to a terminal
  // or file. One path for both makes mkcert write the certificate, then the key.
  const result = spawnSync('sh', ['-c', 'mkcert -ecdsa -cert-file /dev/stdout -key-file /dev/stdout localhost | cat'], {
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  // The exit status is cat's, so a failed mkcert shows up as a missing key.
  const key = result.stdout?.indexOf('-----BEGIN PRIVATE KEY-----') ?? -1;
  if (result.status !== 0 || key <= 0) {
    const cause = result.error?.message ?? result.stderr.toString().trim();
    throw new Error('Could not issue localhost certificate: ' + cause);
  }
  return { cert: result.stdout.subarray(0, key), key: result.stdout.subarray(key) };
}
