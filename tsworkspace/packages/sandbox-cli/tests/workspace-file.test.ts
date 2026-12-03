import { Readable } from 'node:stream';

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { runCli } from '../src/cli.js';
import { baseArgv, onRequest, sendResult, startFakeGateway, stopFakeGateway, type FakeGateway } from './harness.js';

describe('structured workspace files', () => {
  let gateway: FakeGateway;

  beforeEach(async () => {
    gateway = await startFakeGateway();
  });

  afterEach(async () => {
    vi.restoreAllMocks();
    await stopFakeGateway(gateway);
  });

  function input(operation: unknown) {
    vi.spyOn(process, 'stdin', 'get').mockReturnValue(
      Readable.from([Buffer.from(JSON.stringify(operation))]) as typeof process.stdin,
    );
  }

  it('passes a bounded read using the active lease and preserves structured missing-file replies', async () => {
    input({ op: 'read', path: 'src/example.ts', offset: 0 });
    const stdout = vi.spyOn(process.stdout, 'write').mockImplementation(() => true);
    onRequest(gateway, 'sandbox_file_op', (frame, socket) => {
      expect(frame.payload).toMatchObject({
        lease_id: 'lease-1',
        op: { op: 'read', path: 'src/example.ts', offset: 0, max_bytes: 256 * 1024 },
      });
      sendResult(socket, frame.id, { outcome: 'not_found', path: 'src/example.ts' });
    });

    expect(await runCli(baseArgv(gateway, ['fs', 'workspace-op', 'lease-1']))).toBe(0);
    expect(JSON.parse(String(stdout.mock.calls[0]?.[0]))).toEqual({
      outcome: 'not_found',
      path: 'src/example.ts',
    });
  });

  it('refuses path traversal before connecting', async () => {
    input({ op: 'stat', path: 'src/../../outside' });
    const fetch = vi.spyOn(globalThis, 'fetch');
    vi.spyOn(process.stderr, 'write').mockImplementation(() => true);

    expect(await runCli(baseArgv(gateway, ['fs', 'workspace-op', 'lease-1']))).toBe(1);
    expect(fetch).not.toHaveBeenCalled();
  });
});
