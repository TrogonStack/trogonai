import { CoreMachine } from '../src/machine.js';

async function expect(machine, value) {
  let output = '';
  for (let i = 0; i < 128 && output.length < value.length; i++) {
    const batch = await machine.step();
    output += new TextDecoder().decode(batch.output);
    if (batch.halted) throw new Error('GPU firmware halted: ' + batch.reason + ' ' + JSON.stringify(output));
  }
  if (output !== value) throw new Error('Unexpected GPU UART output: ' + JSON.stringify(output));
}

async function run() {
  const [core, firmware] = await Promise.all(['/core', '/firmware'].map(async (path) => (await fetch(path)).blob()));
  const assets = {
    module: core,
    disk: { size: 8192, chunkBytes: 4096, compression: 'raw', chunks: new Map() },
  };
  const boot = {
    kind: 'cold',
    kernel: firmware,
    memoryMiB: 2,
    initrd: new Blob([new Uint8Array(1)]),
    arguments: '',
    initrdGzip: false,
  };
  const devices = { metal: { sharedMemoryMiB: 16 } };
  const first = await CoreMachine.open(assets, boot, devices);
  try {
    await expect(first, 'gpu active\n');
    let refused = false;
    try {
      await first.snapshot();
    } catch (error) {
      if (!String(error.message).includes('Release guest GPU resources')) throw error;
      refused = true;
    }
    if (!refused) throw new Error('Accepted a checkpoint with a live GPU buffer');
    first.write(new TextEncoder().encode('g'));
    const scalar = location.search !== '?gpu' ? 'gpu add_bias 16\n' : '';
    const matrix =
      {
        '?gpu-matrix': 'gpu multiply_matrices 4096\n',
        '?gpu-tiled': 'gpu multiply_matrices_tiled 4096\n',
      }[location.search] ?? '';
    await expect(first, scalar + matrix + 'gpu idle Z\n');
    const state = await first.snapshot();
    const fork = await CoreMachine.open(assets, { kind: 'checkpoint', state }, devices);
    try {
      first.write(new TextEncoder().encode('?a?'));
      fork.write(new TextEncoder().encode('?b?'));
      await Promise.all([expect(first, 'IAA'), expect(fork, 'IBB')]);
    } finally {
      fork.close();
    }
  } finally {
    first.close();
  }
}
try {
  await run();
  await fetch('/result', { method: 'POST', body: 'pass' });
} catch (error) {
  await fetch('/result', { method: 'POST', body: String(error.message).slice(0, 256) });
}
