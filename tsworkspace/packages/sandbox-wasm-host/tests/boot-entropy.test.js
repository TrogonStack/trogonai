import assert from 'node:assert/strict';
import test from 'node:test';

import { bootSeedBytes, fillBootSeed } from '../src/boot-entropy.js';

test('existing browser cold boots keep the 32-byte Linux seed capability', () => {
  assert.equal(bootSeedBytes(undefined), 32);
  assert.equal(bootSeedBytes('linux'), 32);
  const seed = fillBootSeed('linux', (bytes) => bytes.fill(0xa5));
  assert.equal(seed.byteLength, 32);
  assert.equal(
    seed.every((byte) => byte === 0xa5),
    true,
  );
});

test('Darwin browser cold boots draw 32 Linux bytes and 256 independent XNU bytes', () => {
  assert.equal(bootSeedBytes('darwin-xnu'), 288);
  let filled = 0;
  const seed = fillBootSeed('darwin-xnu', (bytes) => {
    filled += 1;
    for (let i = 0; i < bytes.length; i += 1) bytes[i] = i < 32 ? 0x11 : 0x22;
    return bytes;
  });
  assert.equal(filled, 1);
  assert.equal(seed.byteLength, 288);
  assert.equal(
    seed.subarray(0, 32).every((byte) => byte === 0x11),
    true,
  );
  assert.equal(
    seed.subarray(32).every((byte) => byte === 0x22),
    true,
  );
});

test('missing or malformed Darwin seed input fails closed', () => {
  assert.throws(() => bootSeedBytes('guest-binary'), /Unknown boot entropy capability/);
  assert.throws(
    () =>
      fillBootSeed('darwin-xnu', (bytes) => {
        bytes.fill(0);
        bytes.fill(0x11, 0, 32);
        return bytes;
      }),
    /unusable/,
  );
});
