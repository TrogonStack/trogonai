import { readFile } from 'node:fs/promises';

import { describe, expect, it } from 'vitest';

const probes = [
  'darwin-worker.mjs',
  'darwin-cold.mjs',
  'darwin-preview.mjs',
  'darwin-disconnect.mjs',
  'darwin-restart.mjs',
] as const;

describe('Darwin acceptance guest targeting', () => {
  it.each(probes)('%s uses the execution mode selected by the worker manifest', async (probe) => {
    const source = await readFile(new URL(`../acceptance/${probe}`, import.meta.url), 'utf8');
    expect(source).toContain("from './darwin-target.mjs'");
    expect(source).not.toContain("execution_mode: 'native'");
  });
});
