import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { runCli } from '../src/cli.js';
import { baseArgv, onRequest, sendResult, startFakeGateway, stopFakeGateway, type FakeGateway } from './harness.js';

describe('CLI fork idempotency', () => {
  let gateway: FakeGateway;
  let stdout: ReturnType<typeof vi.spyOn>;
  let stderr: ReturnType<typeof vi.spyOn>;
  beforeEach(async () => {
    gateway = await startFakeGateway();
    stdout = vi.spyOn(process.stdout, 'write').mockImplementation(() => true);
    stderr = vi.spyOn(process.stderr, 'write').mockImplementation(() => true);
  });
  afterEach(async () => {
    stdout.mockRestore();
    stderr.mockRestore();
    await stopFakeGateway(gateway);
  });
  it('preserves the caller key for an idempotent public fork', async () => {
    let payload: unknown;
    onRequest(gateway, 'sandbox_fork', (frame, socket) => {
      payload = frame.payload;
      sendResult(socket, frame.id, {
        lease_id: 'fork',
        provider: 'darwin_vm',
        sandbox_id: 'fork',
        evidence_subject: '',
        deadline: { secs_since_epoch: 2000, nanos_since_epoch: 0 },
      });
    });
    expect(
      await runCli(
        baseArgv(gateway, ['fork', 'source', '--idempotency-key', 'shared-key', '--timeout', '120000', '--json']),
      ),
    ).toBe(0);
    expect(payload).toEqual({ source_lease_id: 'source', ttl_seconds: 120, idempotency_key: 'shared-key' });
  });
});
