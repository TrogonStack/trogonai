import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';

import { BrowserMachine } from '../src/index.js';
import { syntheticHaltImage } from './synthetic-halt-image.js';
import { ModuleWorker } from './worker-thread.js';

const core = process.env.SANDBOX_ARM64_CORE;

test(
  'the browser delivers the final UART byte before the instruction halt receipt',
  { skip: !core && 'requires SANDBOX_ARM64_CORE', timeout: 15000 },
  async (t) => {
    globalThis.Worker = ModuleWorker;
    const image = syntheticHaltImage(0x1000n, 65);
    const events = [];
    const guest = await BrowserMachine.open(
      {
        module: new Blob([await readFile(core)]),
        disk: { size: 4096, chunkBytes: 4096, compression: 'raw', chunks: new Map() },
      },
      {
        kind: 'cold',
        memoryMiB: 2,
        kernel: new Blob([image]),
        initrd: new Blob([Uint8Array.of(0)]),
        initrdGzip: false,
        arguments: '',
      },
      {
        async onConsole(bytes) {
          await new Promise((resolve) => setTimeout(resolve, 20));
          events.push(new TextDecoder().decode(bytes));
        },
      },
    );
    t.after(() => guest.close());
    const exit = await guest.closed;
    events.push(exit.kind);
    assert.deepEqual(events, ['A', 'halted']);
    assert.equal(exit.reason, 2);
    assert.equal(exit.programCounter, 0x4000104cn);
    assert.equal(exit.instructions, 4n);
    assert.equal(exit.instruction, 0xffffffff);
  },
);
