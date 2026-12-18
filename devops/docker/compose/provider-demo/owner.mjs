// Run via docker compose exec in the backend container. The Console does not mount this socket.
import { lstatSync } from 'node:fs';
import { request } from 'node:http';

const directory = '/tmp/trogonai-owner';
const socketPath = directory + '/control.sock';

function approve() {
  const [action, ...args] = process.argv.slice(2);
  const fields = new URLSearchParams();
  if (action === 'service') {
    const [agent, slot, access, model] = args;
    if (!['worker-a', 'worker-b', 'worker-c'].includes(agent)) throw new Error();
    fields.set('agent', agent);
    if (slot === 'off' && args.length === 2) {
      fields.set('access', 'off');
    } else {
      if (!['personal', 'work'].includes(slot) || !['models', 'both', 'responses'].includes(access)) throw new Error();
      if (access === 'models' ? args.length !== 3 : args.length !== 4 || !model || model.length > 256)
        throw new Error();
      fields.set('slot', slot);
      fields.set('access', access);
      if (model) fields.set('model', model);
    }
  } else {
    const [slot, requestId] = args;
    if (!['personal', 'work'].includes(slot)) throw new Error();
    fields.set('slot', slot);
    if (action === 'unlock' && args.length === 2 && /^[0-9a-f]{24}$/.test(requestId)) {
      fields.set('requestId', requestId);
    } else if (
      !['expire', 'expire-executor', 'verify-audit'].includes(action) ||
      args.length !== 1 ||
      process.env.PROVIDER_DEMO_ACCEPTANCE !== 'isolated'
    ) {
      throw new Error();
    }
  }

  const parent = lstatSync(directory);
  const socket = lstatSync(socketPath);
  if (
    !parent.isDirectory() ||
    parent.uid !== process.getuid() ||
    parent.mode & 0o077 ||
    !socket.isSocket() ||
    socket.uid !== parent.uid ||
    socket.mode & 0o177
  )
    throw new Error();

  const body = fields.toString();
  return new Promise((resolve, reject) => {
    const req = request({
      socketPath,
      method: 'POST',
      path: '/' + action,
      agent: false,
      headers: { 'Content-Type': 'application/x-www-form-urlencoded', 'Content-Length': Buffer.byteLength(body) },
      signal: AbortSignal.timeout(30_000),
    });
    req.once('error', reject);
    req.once('response', (reply) => {
      reply.once('error', reject);
      reply.once('end', () => resolve(reply.statusCode));
      reply.resume();
    });
    req.end(body);
  });
}

try {
  process.stdout.write(String(await approve()));
} catch {
  console.error('Cannot contact the private provider demo control socket.');
  process.exitCode = 1;
}
