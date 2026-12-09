import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { describe, expect, it } from 'vitest';

const moduleUrl = new URL('../acceptance/darwin-lifecycle.mjs', import.meta.url).href;

async function lifecycleModule() {
  return import(/* @vite-ignore */ moduleUrl);
}

async function waitForFile(path: string) {
  const deadline = Date.now() + 2000;
  while (Date.now() < deadline) {
    try {
      return await readFile(path, 'utf8');
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== 'ENOENT') throw error;
    }
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  throw new Error('timed out waiting for ' + path);
}

describe('Darwin worker lifecycle acceptance', () => {
  it('writes the restart request and returns the replacement worker receipt', async () => {
    const root = await mkdtemp(join(tmpdir(), 'darwin-lifecycle-'));
    try {
      const { requestWorkerRestart } = await lifecycleModule();
      const pending = requestWorkerRestart(root, 'lease-123', { timeoutMs: 2000, pollMs: 10 });
      const request = JSON.parse(await waitForFile(join(root, 'lifecycle-request-1.json')));
      expect(request).toEqual({
        schema: 'native-worker-lifecycle-request-v1',
        sequence: 1,
        action: 'restart',
        lease_id: 'lease-123',
      });
      const response = {
        schema: 'native-worker-lifecycle-response-v1',
        sequence: 1,
        status: 'restarted',
        lease_id: 'lease-123',
        old_worker_pid: 100,
        replacement_worker_pid: 101,
        old_host_absent: true,
        fresh_worker_current_leases: 0,
      };
      await writeFile(join(root, 'lifecycle-response-1.json'), JSON.stringify(response));
      await expect(pending).resolves.toEqual(response);
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });

  it('fails when the replacement worker never answers', async () => {
    const root = await mkdtemp(join(tmpdir(), 'darwin-lifecycle-'));
    try {
      const { requestWorkerRestart } = await lifecycleModule();
      await expect(requestWorkerRestart(root, 'lease-123', { timeoutMs: 20, pollMs: 5 })).rejects.toThrow(
        'worker restart response timed out',
      );
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });
});
