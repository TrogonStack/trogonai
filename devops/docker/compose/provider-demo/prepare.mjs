import { execFileSync, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';

import {
  registrationSnapshot,
  saveRegistrations,
} from '../../../../tsworkspace/apps/console/src/server/compose-demo.ts';
import { localhostTLS } from '../../../../tsworkspace/apps/console/src/server/localhost-tls.ts';
import { loadPlanDeployment } from '../../../../tsworkspace/apps/console/src/server/plan-config.ts';

function provision(metadata) {
  const ca = execFileSync('mkcert', ['-CAROOT'], { encoding: 'utf8' }).trim();
  const issuer = createHash('sha256')
    .update(readFileSync(join(ca, 'rootCA.pem')))
    .digest('base64url');
  const { cert, key } = localhostTLS();
  try {
    return Buffer.from(JSON.stringify({ metadata, leaf: { cert: cert.toString(), key: key.toString(), issuer } }));
  } finally {
    key.fill(0);
  }
}

try {
  const save = process.argv[2] === '--save-registrations';
  if (process.argv.length !== (save ? 3 : 2)) throw new Error();
  const deployment = loadPlanDeployment(process.env.TROGONAI_CONSOLE_CONFIG_FILE);
  const root = join(homedir(), '.local', 'share', 'trogonai', 'console');
  const metadata = registrationSnapshot(root, deployment, save);
  const file = join(import.meta.dirname, 'compose.yaml');
  const command = ['compose', '-f', file, 'run', '--rm', '--no-deps', '-T', 'setup'];
  if (save) command.push('node', '/app/setup.mjs', '--save-registrations');
  const input = save ? Buffer.from(JSON.stringify(metadata)) : provision(metadata);
  const result = spawnSync('docker', command, { input, stdio: ['pipe', 'pipe', 'inherit'], maxBuffer: 16384 });
  input.fill(0);
  if (result.status !== 0) throw new Error();
  if (save) saveRegistrations(root, deployment, JSON.parse(result.stdout.toString()));
} catch {
  console.error('Could not prepare the Console. Verify mkcert, deployment, saved registration and the demo volume.');
  process.exitCode = 1;
}
