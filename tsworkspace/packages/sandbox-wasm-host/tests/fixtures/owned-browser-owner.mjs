import { readFile } from 'node:fs/promises';
import { setTimeout as delay } from 'node:timers/promises';

import { nodeCommand } from '../owned-browser-node-command.js';
import { OwnedBrowserProcess } from '../owned-browser-process.js';

const [directory, custodyPath] = process.argv.slice(2);
const command = nodeCommand([new URL('./owned-browser-parent.mjs', import.meta.url).pathname, directory, 'running']);
const owned = new OwnedBrowserProcess(command.executable, command.args, { custodyPath });
while (true) {
  try {
    await readFile(directory + '/ready');
    break;
  } catch {}
  await delay(10);
}
owned.capture();
process.exit(19);
