import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';

import { wsconnect } from '@nats-io/nats-core';
import { connect } from '@nats-io/transport-node';

export async function startNats(t, extraConfig = '', viaWebSocket = false) {
  if (viaWebSocket) extraConfig += '\nwebsocket { host: "127.0.0.1", port: -1, no_tls: true }';
  const dir = await mkdtemp(join(tmpdir(), 'connect-nats-'));
  const config = join(dir, 'server.conf');
  await writeFile(config, 'host: 127.0.0.1\nport: -1\n' + extraConfig);
  const server = spawn(process.env.NATS_SERVER || 'nats-server', ['-c', config], {
    stdio: ['ignore', 'ignore', 'pipe'],
  });
  const exit = once(server, 'exit');
  let connection;
  t.after(async () => {
    await connection?.close();
    server.kill();
    await exit;
    await rm(dir, { recursive: true, force: true });
  });
  const lines = createInterface({ input: server.stderr });
  const ready = new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error('NATS server startup timed out')), 10000);
    timer.unref();
    let address;
    lines.on('line', (line) => {
      const listener = viaWebSocket
        ? /Listening for websocket clients on (ws:\/\/127\.0\.0\.1:\d+)/
        : /Listening for client connections on (127\.0\.0\.1:\d+)/;
      address ??= listener.exec(line)?.[1];
      if (address && line.includes('Server is ready')) {
        clearTimeout(timer);
        resolve(address);
      }
    });
    server.once('error', reject);
    server.once('exit', () => reject(new Error('NATS server exited during startup')));
  });
  connection = await (viaWebSocket ? wsconnect : connect)({ servers: await ready });
  return connection;
}
