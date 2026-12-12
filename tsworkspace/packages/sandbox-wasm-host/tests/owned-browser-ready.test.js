import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import { syncBuiltinESMExports } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';

import { publishReady } from './owned-browser-ready.js';

async function directory(t) {
  const path = await fs.mkdtemp(join(tmpdir(), 'owned-ready-test-'));
  t.after(() => fs.rm(path, { recursive: true, force: true }));
  return path;
}

test('readers cannot see partial JSON while the readiness writer is paused', async (t) => {
  const path = await directory(t);
  const destination = join(path, 'ready');
  const payload = JSON.stringify({ parent: 42042, child: 42043 });
  let release;
  let started;
  const resume = new Promise((resolve) => {
    release = resolve;
  });
  const paused = new Promise((resolve) => {
    started = resolve;
  });
  const originalWrite = fs.writeFile;
  fs.writeFile = async (target, data, options) => {
    await originalWrite(target, data.slice(0, 5), options);
    started();
    await resume;
    await fs.appendFile(target, data.slice(5));
  };
  syncBuiltinESMExports();
  const pending = publishReady(destination, payload);
  try {
    await paused;
    const visible = await fs.readFile(destination, 'utf8').catch((error) => {
      if (error.code !== 'ENOENT') throw error;
      return undefined;
    });
    assert.equal(visible, undefined, 'readers must see absence while only partial JSON has been written');
  } finally {
    release();
    try {
      await pending;
    } finally {
      fs.writeFile = originalWrite;
      syncBuiltinESMExports();
    }
  }
  assert.deepEqual(JSON.parse(await fs.readFile(destination, 'utf8')), { parent: 42042, child: 42043 });
  assert.deepEqual(await fs.readdir(path), ['ready']);
});

test('an existing readiness marker is never overwritten and temporary files are removed', async (t) => {
  const path = await directory(t);
  const destination = join(path, 'ready');
  await publishReady(destination, 'first');
  await assert.rejects(publishReady(destination, 'second'), (error) => error.code === 'EEXIST');
  assert.equal(await fs.readFile(destination, 'utf8'), 'first');
  assert.deepEqual(await fs.readdir(path), ['ready']);
});

test('a failed readiness write publishes nothing and removes its private temporary file', async (t) => {
  const path = await directory(t);
  const destination = join(path, 'ready');
  const originalWrite = fs.writeFile;
  const sentinel = new Error('injected partial write failure');
  fs.writeFile = async (target, data, options) => {
    await originalWrite(target, data.slice(0, 2), options);
    throw sentinel;
  };
  syncBuiltinESMExports();
  try {
    await assert.rejects(publishReady(destination, 'complete payload'), (error) => error === sentinel);
  } finally {
    fs.writeFile = originalWrite;
    syncBuiltinESMExports();
  }
  assert.deepEqual(await fs.readdir(path), []);
});
