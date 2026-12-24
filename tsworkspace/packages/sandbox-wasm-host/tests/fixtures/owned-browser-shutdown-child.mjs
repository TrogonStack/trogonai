import { spawn } from 'node:child_process';
import { writeFileSync } from 'node:fs';

const [directory, role] = process.argv.slice(2);
if (role === 'late') {
  writeFileSync(directory + '/late', String(process.pid), { flag: 'wx' });
  setTimeout(() => process.exit(0), 500);
} else {
  process.once('SIGTERM', () => {
    spawn(process.execPath, [new URL(import.meta.url).pathname, directory, 'late'], { stdio: 'ignore' }).unref();
    process.exit(0);
  });
  writeFileSync(directory + '/ready', String(process.pid), { flag: 'wx' });
  setTimeout(() => process.exit(3), 3000);
}
