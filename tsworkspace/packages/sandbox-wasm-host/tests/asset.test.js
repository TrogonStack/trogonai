import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import test from 'node:test';

import { resolveAsset } from '../src/asset.js';

test('a failed cache write releases the handle and a concurrent retry repairs the pinned bytes once', async (t) => {
  const expected = Uint8Array.of(4, 7, 11, 18);
  const digest = createHash('sha256').update(expected).digest('hex');
  const reference = { url: 'https://assets.example.org/module', byteLength: expected.length, sha256: digest };
  let present = false,
    cached = [],
    busy = false,
    fail = true,
    downloads = 0;
  let queued = Promise.resolve();
  const locks = {
    request(name, f) {
      assert.equal(name, 'trogon-sandbox-assets-v1/' + digest);
      const next = queued.then(f);
      queued = next.catch(() => {});
      return next;
    },
  };
  const file = {
    getFile: () => new Blob([Uint8Array.from(cached)]),
    createSyncAccessHandle() {
      assert.equal(busy, false);
      busy = true;
      return {
        truncate: () => {
          cached = [];
        },
        write(bytes, { at }) {
          if (fail && at === 1) return 0;
          cached[at] = bytes[0];
          return 1;
        },
        flush() {},
        close() {
          busy = false;
        },
      };
    },
  };
  const directory = {
    getFileHandle(name, options) {
      assert.equal(name, digest);
      if (!present && !options?.create) throw new DOMException('Missing', 'NotFoundError');
      present = true;
      return file;
    },
  };
  const storage = { getDirectory: async () => ({ getDirectoryHandle: async () => directory }) };
  for (const [key, value] of Object.entries({ storage, locks })) {
    const original = Object.getOwnPropertyDescriptor(navigator, key);
    Object.defineProperty(navigator, key, { configurable: true, value });
    t.after(() => {
      if (original) Object.defineProperty(navigator, key, original);
      else delete navigator[key];
    });
  }
  t.mock.method(globalThis, 'fetch', async () => {
    downloads++;
    return new Response(expected);
  });
  await assert.rejects(resolveAsset(reference), /write made no progress/);
  assert.equal(busy, false);
  assert.deepEqual(cached, [4]);
  fail = false;
  const results = await Promise.all([resolveAsset(reference), resolveAsset(reference)]);
  assert.equal(downloads, 2);
  for (const result of results) assert.deepEqual(new Uint8Array(await result.arrayBuffer()), expected);
  cached[0] ^= 1;
  assert.deepEqual(new Uint8Array(await (await resolveAsset(reference)).arrayBuffer()), expected);
  assert.equal(downloads, 3);
});
