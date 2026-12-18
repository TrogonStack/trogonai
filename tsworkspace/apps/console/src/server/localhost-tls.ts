import { execFileSync, spawnSync } from 'node:child_process';
import { existsSync } from 'node:fs';
import { join } from 'node:path';

export function localhostTLS() {
  const root = execFileSync('mkcert', ['-CAROOT'], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }).trim();
  if (!existsSync(join(root, 'rootCA.pem')) || !existsSync(join(root, 'rootCA-key.pem'))) {
    throw new Error('Missing development CA');
  }
  // Use dedicated pipes so the leaf key never goes to a terminal or file.
  const result = spawnSync('mkcert', ['-ecdsa', '-cert-file', '/dev/fd/1', '-key-file', '/dev/fd/3', 'localhost'], {
    stdio: ['ignore', 'pipe', 'ignore', 'pipe'],
  });
  if (result.status !== 0 || !result.output[3]) throw new Error('Could not issue localhost certificate');
  return { cert: result.stdout, key: result.output[3] };
}
