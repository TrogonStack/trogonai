import { spawn } from 'node:child_process';
import { access } from 'node:fs/promises';
import { setTimeout as delay } from 'node:timers/promises';

import { nodeCommand } from '../owned-browser-node-command.js';
import { publishReady } from '../owned-browser-ready.js';
const [directory, role, index] = process.argv.slice(2);
setTimeout(() => process.exit(3), 20000);
if (role === 'child') {
  await publishReady(directory + '/child-' + index, JSON.stringify({ pid: process.pid }));
  setInterval(() => {}, 1000);
} else {
  const children = [];
  for (let i = 0; i < 9; i++) {
    const command = nodeCommand([new URL(import.meta.url).pathname, directory, 'child', String(i)]);
    children.push(spawn(command.executable, command.args, { stdio: 'ignore' }));
  }
  for (let i = 0; i < 9; i++)
    while (true) {
      try {
        await access(directory + '/child-' + i);
        break;
      } catch {}
      await delay(10);
    }
  await publishReady(
    directory + '/ready.json',
    JSON.stringify({ owner: process.pid, children: children.map((child) => child.pid) }),
  );
  setInterval(() => {}, 1000);
}
