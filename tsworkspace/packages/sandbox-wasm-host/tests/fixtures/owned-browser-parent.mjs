import { spawn } from 'node:child_process';
import { access } from 'node:fs/promises';
import { setTimeout as delay } from 'node:timers/promises';

import { nodeCommand } from '../owned-browser-node-command.js';
import { publishReady } from '../owned-browser-ready.js';

const [directory, mode, role] = process.argv.slice(2);
if (mode === 'ignore-term') process.on('SIGTERM', () => {});
setTimeout(() => process.exit(3), 10000);
if (role === 'child') {
  await publishReady(directory + '/child-ready', String(process.pid));
  setInterval(() => {}, 1000);
} else {
  const command = nodeCommand([new URL(import.meta.url).pathname, directory, mode, 'child']);
  const child = spawn(command.executable, command.args, {
    stdio: 'ignore',
  });
  while (true) {
    try {
      await access(directory + '/child-ready');
      break;
    } catch {}
    await delay(10);
  }
  await publishReady(directory + '/ready', JSON.stringify({ parent: process.pid, child: child.pid }));
  if (mode === 'parent-exits') {
    while (true) {
      try {
        await access(directory + '/release-parent');
        process.exit(0);
      } catch {}
      await delay(10);
    }
  }
  setInterval(() => {}, 1000);
}
