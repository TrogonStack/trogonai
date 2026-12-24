import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import test from 'node:test';
import { setTimeout as sleep } from 'node:timers/promises';

import { BrowserMachine } from '../src/index.js';
import { ModuleWorker } from './worker-thread.js';

globalThis.Worker = ModuleWorker;
const directory = process.env.SANDBOX_WASM_FIXTURES;

async function blob(path) {
  return new Blob([await readFile(join(directory, path))]);
}

async function loadAssets() {
  const manifest = JSON.parse(await (await blob('disk.json')).text());
  const chunks = new Map();
  for (const index of manifest.presentChunks) {
    chunks.set(index, await blob('chunks/' + index + '.bin'));
  }
  return {
    module: await blob('runtime.wasm'),
    disk: {
      size: manifest.totalBytes,
      chunkBytes: manifest.chunkSize,
      compression: manifest.compression,
      chunks,
    },
  };
}

function terminal() {
  const decoder = new TextDecoder();
  const session = { text: '', options: {} };
  session.options.onConsole = (bytes) => {
    session.text += decoder.decode(bytes, { stream: true });
  };
  return session;
}

async function command(session, machine, input, receipt) {
  const start = session.text.length;
  const deadline = Date.now() + 240_000;
  let retryAt = 0;
  while (Date.now() < deadline) {
    if (receipt.test(session.text.slice(start))) return;
    if (Date.now() >= retryAt) {
      machine.write('\r' + input + '\r');
      retryAt = Date.now() + 2500;
    }
    await sleep(100);
  }
  assert.fail('Timed out waiting for the guest receipt ' + receipt);
}

test('an aborted launch rejects before guest work starts', async () => {
  const reason = Error('lease canceled');
  await assert.rejects(BrowserMachine.open({}, {}, { signal: AbortSignal.abort(reason) }), reason);
});

test(
  'operator image cold boots, restores and forks independent writes',
  {
    skip: !directory && 'requires SANDBOX_WASM_FIXTURES',
  },
  async (t) => {
    const assets = await loadAssets();
    const cold = {
      kind: 'cold',
      kernel: await blob('kernel'),
      initrd: await blob('initrd.cpio.gz'),
      initrdGzip: true,
      memoryMiB: 512,
      arguments: 'serial=3 rd=disk0s2 -s -trgclone',
      entropy: 'darwin-xnu',
    };
    const restored = { kind: 'bootSnapshot', state: await blob('snapshot.kwsn') };
    for (const source of [cold, restored]) {
      const parent = terminal();
      const machine = await BrowserMachine.open(assets, source, parent.options);
      t.after(() => machine.close());
      await command(parent, machine, 'uname -s -m', /Darwin\s+arm64/);
      await command(
        parent,
        machine,
        "printf 'Goodbye, World!\\n' >/tmp/receipt; cksum /tmp/receipt",
        /2747902096\s+16\s+\/tmp\/receipt/,
      );
      if (source === restored) {
        const saved = { kind: 'checkpoint', state: await machine.checkpoint() };
        const chunks = new Map(assets.disk.chunks);
        chunks.delete(chunks.keys().next().value);
        await assert.rejects(
          BrowserMachine.open({ ...assets, disk: { ...assets.disk, chunks } }, saved),
          /base disk differs/,
        );
        const differentCore = new Blob([assets.module, Uint8Array.of(0, 2, 1, 88)]);
        await assert.rejects(
          BrowserMachine.open({ ...assets, module: differentCore }, saved),
          /runtime or base disk differs/,
        );
        const child = terminal();
        const fork = await machine.fork(child.options);
        t.after(() => fork.close());
        await command(child, fork, 'cksum /tmp/receipt', /2747902096\s+16\s+\/tmp\/receipt/);
        await command(child, fork, 'printf child >/tmp/receipt; wc -c </tmp/receipt', /[\r\n]\s*5\s*[\r\n]/);
        await command(parent, machine, 'cksum /tmp/receipt', /2747902096\s+16\s+\/tmp\/receipt/);
        fork.close();
      }
      machine.close();
      assert.deepEqual(await machine.closed, { kind: 'closed' });
    }
    const deadline = Date.now() + 5000;
    while (ModuleWorker.live.size && Date.now() < deadline) await sleep(20);
    assert.equal(ModuleWorker.live.size, 0);
  },
);
