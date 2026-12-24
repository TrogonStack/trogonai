import assert from 'node:assert/strict';
import { test } from 'node:test';

import * as hosting from '@trogonai/board-hosting';

test('the compiled package mounts the native backend through its public exports', () => {
  assert.deepEqual(Object.keys(hosting).sort(), ['trogonAiBackend', 'trogonAiBlob', 'trogonBoard']);
  const mounted = hosting.trogonBoard({
    url: 'https://board.example.test/api/board',
    gateway: {
      url: 'https://gateway.example.test/compat/vercel',
      credentialFor: () => null,
      trust: { grants: async () => [] },
    },
  });
  assert.equal(typeof mounted.GET, 'function');
  assert.equal(mounted.POST, mounted.GET);
  assert.equal(mounted.GET, mounted.team.fetch);
  assert.equal(typeof mounted.backend.runWatchers, 'function');
});
