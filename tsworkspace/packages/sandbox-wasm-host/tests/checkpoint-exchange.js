import { execFile } from 'node:child_process';
import { createReadStream, createWriteStream } from 'node:fs';
import { mkdtemp, rm, stat } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { Transform } from 'node:stream';
import { pipeline } from 'node:stream/promises';
import { promisify } from 'node:util';

export async function exchangeCheckpoint(req, res, executable, testName, maxBytes) {
  if (req.headers.origin !== 'http://127.0.0.1:' + req.socket.localPort) {
    res.writeHead(403).end();
    return;
  }
  const dir = await mkdtemp(join(tmpdir(), 'guest-checkpoint-'));
  try {
    const input = join(dir, 'browser');
    const output = join(dir, 'wasmtime');
    let length = 0;
    const limit = new Transform({
      transform(chunk, _, done) {
        length += chunk.length;
        if (length > maxBytes) done(new Error('Checkpoint exceeds fixture limit'));
        else done(null, chunk);
      },
    });
    await pipeline(req, limit, createWriteStream(input, { flags: 'wx', mode: 0o600 }));
    await promisify(execFile)(executable, ['--ignored', '--exact', testName], {
      env: { ...process.env, SANDBOX_CHECKPOINT_IN: input, SANDBOX_CHECKPOINT_OUT: output },
      timeout: 240_000,
    });
    const size = (await stat(output)).size;
    if (!size || size > maxBytes) throw new Error('Invalid returned checkpoint size');
    res.writeHead(200, { 'Content-Length': size, 'Content-Type': 'application/octet-stream' });
    await pipeline(createReadStream(output), res);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
}
