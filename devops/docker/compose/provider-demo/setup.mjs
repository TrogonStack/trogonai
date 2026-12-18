import { homedir } from 'node:os';
import { join } from 'node:path';

import { exportRegistrations, prepareCompose } from './src/server/compose-demo.ts';

try {
  process.umask(0o077);
  let input = '';
  process.stdin.setEncoding('utf8');
  for await (const chunk of process.stdin) {
    input += chunk;
    if (input.length > 32768) throw new Error();
  }

  const root = join(homedir(), '.local', 'share', 'trogonai', 'console');
  if (process.argv[2] === '--save-registrations' && !process.stdout.isTTY) {
    process.stdout.write(JSON.stringify(exportRegistrations(root, JSON.parse(input))));
  } else {
    prepareCompose(root, JSON.parse(input));
  }
} catch {
  console.error(
    'Invalid Console setup or conflicting installation. Existing registrations will not be overwritten.',
  );
  process.exitCode = 1;
}
