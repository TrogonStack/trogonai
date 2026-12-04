import assert from 'node:assert/strict';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';

import { sourceMetadata } from '../scripts/run-acceptance.ts';

test('extracted acceptance preserves the bundle source metadata without requiring a checkout', async () => {
  const root = await mkdtemp(join(tmpdir(), 'board-provenance-test-'));
  try {
    await mkdir(join(root, 'hosting'));
    await writeFile(
      join(root, 'provenance.json'),
      JSON.stringify({ source: { commit: 'a'.repeat(40), dirty: true }, binarySourceLink: 'unverified' }),
    );
    assert.deepEqual(await sourceMetadata(join(root, 'hosting')), {
      source: { revision: 'a'.repeat(40), dirty: true },
    });
    await writeFile(join(root, 'provenance.json'), JSON.stringify({ source: { commit: 'invalid', dirty: true } }));
    await assert.rejects(sourceMetadata(join(root, 'hosting')));
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});
