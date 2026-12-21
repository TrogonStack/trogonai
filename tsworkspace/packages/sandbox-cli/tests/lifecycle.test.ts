import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { runCli } from '../src/cli.js';
import { baseArgv, onRequest, sendResult, startFakeGateway, stopFakeGateway, type FakeGateway } from './harness.js';

const time = { secs_since_epoch: 2_000, nanos_since_epoch: 0 };

describe('lease lifecycle', () => {
  let gateway: FakeGateway;

  beforeEach(async () => {
    gateway = await startFakeGateway();
  });

  afterEach(async () => {
    vi.restoreAllMocks();
    await stopFakeGateway(gateway);
  });

  it.each([
    ['pause', ['--max-seconds', '90'], { max_paused_seconds: 90 }, { outcome: 'paused', reap_at: time }],
    ['resume', [], {}, { outcome: 'resumed', deadline: time }],
    [
      'suspend',
      ['--max-seconds', '180', '--level', 'memory'],
      { max_suspended_seconds: 180, level: 'memory' },
      { outcome: 'suspended', level: 'memory', reap_at: time },
    ],
    ['wake', [], {}, { outcome: 'woken', deadline: time }],
  ] as const)('sends %s and prints its receipt', async (verb, options, fields, response) => {
    const stdout = vi.spyOn(process.stdout, 'write').mockImplementation(() => true);
    let request: unknown;
    onRequest(gateway, `sandbox_${verb}_lease`, (frame, socket) => {
      request = frame.payload;
      sendResult(socket, frame.id, response);
    });
    expect(await runCli(baseArgv(gateway, [verb, 'vm', ...options, '--json']))).toBe(0);
    expect(request).toEqual({ lease_id: 'vm', ...fields });
    expect(JSON.parse(String(stdout.mock.calls[0]?.[0]))).toEqual(response);
  });

  it('fails when the provider refuses pause', async () => {
    const stderr = vi.spyOn(process.stderr, 'write').mockImplementation(() => true);
    onRequest(gateway, 'sandbox_pause_lease', (frame, socket) =>
      sendResult(socket, frame.id, { outcome: 'unsupported' }),
    );
    expect(await runCli(baseArgv(gateway, ['pause', 'vm']))).toBe(1);
    expect(stderr.mock.calls.flat().join('')).toContain('pause is unsupported');
  });

  it('refuses a zero suspension limit before connecting', async () => {
    const fetch = vi.spyOn(globalThis, 'fetch');
    vi.spyOn(process.stderr, 'write').mockImplementation(() => true);
    expect(await runCli(baseArgv(gateway, ['suspend', 'vm', '--max-seconds', '0']))).toBe(1);
    expect(fetch).not.toHaveBeenCalled();
  });
});
