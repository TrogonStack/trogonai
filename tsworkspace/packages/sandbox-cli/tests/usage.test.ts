import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { runCli } from '../src/cli.js';
import { baseArgv, onRequest, sendResult, startFakeGateway, stopFakeGateway, type FakeGateway } from './harness.js';

describe('CLI public accounting', () => {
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

  it.each([
    { args: ['usage'], tool: 'sandbox_tenant_usage', request: {}, response: { live_leases: 1, cpu_seconds: 2 } },
    {
      args: ['usage', 'lease-1'],
      tool: 'sandbox_usage',
      request: { lease_id: 'lease-1' },
      response: { cpu_seconds: 2, memory_mib: 512 },
    },
    {
      args: ['limits'],
      tool: 'sandbox_account_limits',
      request: {},
      response: { active_leases: 1, max_active_leases: 3 },
    },
  ])('reads $tool through the CLI and prints its exact JSON', async ({ args, tool, request, response }) => {
    let payload: unknown;
    onRequest(gateway, tool, (frame, socket) => {
      payload = frame.payload;
      sendResult(socket, frame.id, response);
    });
    expect(await runCli(baseArgv(gateway, [...args, '--json']))).toBe(0);
    expect(payload).toEqual(request);
    expect(JSON.parse(stdout.mock.calls.flat().join(''))).toEqual(response);
  });
});
