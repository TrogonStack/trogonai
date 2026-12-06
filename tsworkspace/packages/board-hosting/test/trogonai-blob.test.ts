import assert from 'node:assert/strict';
import { test } from 'node:test';

import { type NextNatsBlobClient, trogonAiBlob } from '../src/index.ts';

const key = 'board/attachments/file.json';
const contentType = 'application/json';

test('the next-nats blob adapter keeps Board keys private and immutable', async () => {
  const data = new TextEncoder().encode('{"fixture":true}');
  const writes: Array<{ key: string; data: Uint8Array; contentType: string }> = [];
  const blob: NextNatsBlobClient = {
    async put(pathname, bytes, options) {
      assert.deepEqual(options, { access: 'private', addRandomSuffix: false, allowOverwrite: false, contentType });
      if (writes.length > 0) throw new Error('object already exists');
      writes.push({ key: pathname, data: bytes, contentType: options.contentType });
    },
    async get(pathname, options) {
      assert.deepEqual(options, { access: 'private' });
      const saved = writes.find((entry) => entry.key === pathname);
      if (!saved) return null;
      return {
        statusCode: 200,
        stream: new Blob([new Uint8Array(saved.data)]).stream(),
        blob: { contentType: saved.contentType },
      };
    },
  };
  const store = trogonAiBlob(blob);

  assert.equal(await store.get(key), null);
  assert.equal(store.uploadUrl, undefined);
  await store.put(key, data, contentType);
  await assert.rejects(store.put(key, new Uint8Array(), contentType), /object already exists/);
  const stored = await store.get(key);
  assert.ok(stored);
  assert.equal(stored.contentType, contentType);
  assert.deepEqual(new Uint8Array(await new Response(stored.data as ReadableStream<Uint8Array>).arrayBuffer()), data);
  assert.equal(writes[0]?.key, key);
});

test('the next-nats blob adapter accepts only relative object keys', async () => {
  const blob: NextNatsBlobClient = {
    put: () => assert.fail('unsafe key reached next-nats put'),
    get: () => assert.fail('unsafe key reached next-nats get'),
  };
  const store = trogonAiBlob(blob);
  for (const key of [
    'https://fixtures.invalid/a',
    '/absolute',
    'board//files',
    'board/../a',
    'board/./a',
    'board/a?download=1',
    'board/a#fragment',
  ]) {
    await assert.rejects(store.put(key, new Uint8Array(), contentType), /relative object key/);
    await assert.rejects(store.get(key), /relative object key/);
  }
});
