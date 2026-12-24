import assert from 'node:assert/strict';
import test from 'node:test';

import { checkpointBlob, readCheckpoint } from '../src/checkpoint.js';
import { sha256 } from '../src/digest.js';
import { prepareDisk } from '../src/disk.js';

const disk = (entries) => ({ size: 8192, chunkBytes: 4096, compression: 'deflate', chunks: new Map(entries) });

test('sparse disk identity includes chunk position, packed bytes and geometry', async () => {
  const base = new Blob(['a']);
  const first = await prepareDisk(
    disk([
      [0, base],
      [1, new Blob(['b'])],
    ]),
  );
  const second = await prepareDisk(
    disk([
      [1, new Blob(['b'])],
      [0, base],
    ]),
  );
  assert.deepEqual(first.digest, second.digest);
  assert.equal(
    Buffer.from(first.digest).toString('hex'),
    '6a7a318a11592ab815f85c57d86f0668e49413da61226f99c5e6e466116732a9',
  );
  assert.deepEqual([...first.bitmap], [3]);
  const one = await prepareDisk(disk([[0, base]]));
  const moved = await prepareDisk(disk([[1, base]]));
  assert.notDeepEqual(one.digest, moved.digest);
  assert.notDeepEqual(one.digest, (await prepareDisk({ ...disk([[0, base]]), size: 16384 })).digest);
  await assert.rejects(prepareDisk(disk([[2, base]])), /outside/);
});

test('checkpoint checks runtime, sparse disk and guest state bytes', async () => {
  const runtime = await sha256(Uint8Array.of(1));
  const base = await sha256(Uint8Array.of(2));
  const state = Uint8Array.of(4, 5, 6);
  const blob = await checkpointBlob(runtime, base, state);
  assert.deepEqual(await readCheckpoint(blob, runtime, base), state);
  await assert.rejects(readCheckpoint(blob, base, runtime), /differs/);
  await assert.rejects(readCheckpoint(blob, runtime, runtime), /differs/);
  await assert.rejects(readCheckpoint(new Blob([blob.slice(0, -1), 'x']), runtime, base), /Damaged/);
});
