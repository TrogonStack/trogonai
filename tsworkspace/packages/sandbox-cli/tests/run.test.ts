import type { WsFrame } from '@trogonai/sandbox-ws-client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { runCli } from '../src/cli.js';
import { baseArgv, onRequest, sendResult, startFakeGateway, stopFakeGateway, type FakeGateway } from './harness.js';

describe('sandbox run guest routing', () => {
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

  it.each(['wasm', 'native', 'emulated'] as const)(
    'routes Darwin %s, returns command status and stops the lease',
    async (mode) => {
      let payload: Extract<WsFrame, { kind: 'request' }>['payload'];
      let stopped = false;
      onRequest(gateway, 'sandbox_lease', (frame, socket) => {
        payload = frame.payload;
        sendResult(socket, frame.id, {
          lease_id: 'guest',
          provider: 'darwin_vm',
          sandbox_id: 'guest',
          evidence_subject: '',
          deadline: { secs_since_epoch: 2000, nanos_since_epoch: 0 },
        });
      });
      onRequest(gateway, 'sandbox_run_command', (frame, socket) =>
        sendResult(socket, frame.id, {
          outcome: 'completed',
          exit_code: 7,
          stdout: [...Buffer.from('hello')],
          stderr: [...Buffer.from('diagnostic')],
        }),
      );
      onRequest(gateway, 'sandbox_stop_lease', (frame, socket) => {
        stopped = true;
        sendResult(socket, frame.id, { outcome: 'stopped' });
      });
      const code = await runCli(
        baseArgv(gateway, [
          'run',
          '--image',
          'images.example/guest:test',
          '--guest',
          'darwin/arm64',
          '--execution-mode',
          mode,
          '--provider',
          'darwin_vm',
          '--cpu-seconds',
          '60',
          '--memory-mib',
          '512',
          '--working-dir',
          '/tmp',
          '--',
          '/bin/probe',
        ]),
      );
      expect(code).toBe(7);
      expect(payload).toMatchObject({
        provider_pref: ['darwin_vm'],
        spec: {
          cpu_seconds: 60,
          memory_mib: 512,
          working_dir: '/tmp',
          platform: { guest: { os: 'darwin', architecture: 'arm64', execution_mode: mode } },
        },
      });
      expect(stopped).toBe(true);
      expect(stdout.mock.calls.flat().join('')).toBe('hello');
      expect(stderr.mock.calls.flat().join('')).toBe('diagnostic');
    },
  );

  it('stops the created lease when command execution fails', async () => {
    let stopped = false;
    onRequest(gateway, 'sandbox_lease', (frame, socket) =>
      sendResult(socket, frame.id, {
        lease_id: 'guest',
        provider: 'mock',
        sandbox_id: 'guest',
        evidence_subject: '',
        deadline: { secs_since_epoch: 2000, nanos_since_epoch: 0 },
      }),
    );
    onRequest(gateway, 'sandbox_run_command', (frame, socket) =>
      socket.send(
        JSON.stringify({ kind: 'response', id: frame.id, error: { code: 'lease_denied', message: 'backend refusal' } }),
      ),
    );
    onRequest(gateway, 'sandbox_stop_lease', (frame, socket) => {
      stopped = true;
      sendResult(socket, frame.id, { outcome: 'stopped' });
    });
    expect(await runCli(baseArgv(gateway, ['run', '--image', 'example/guest', '--', '/bin/probe']))).toBe(1);
    expect(stopped).toBe(true);
  });

  it.each([
    ['--execution-mode', 'wasm'],
    ['--guest', 'darwin'],
    ['--provider', 'unknown'],
    ['--cpu-seconds', '-1'],
    ['--memory-mib', 'NaN'],
  ])('refuses invalid selection %j before leasing', async (...selection) => {
    let leased = false;
    onRequest(gateway, 'sandbox_lease', () => {
      leased = true;
    });
    expect(
      await runCli(
        baseArgv(gateway, ['run', '--image', 'images.example/guest:test', ...selection, '--', '/bin/probe']),
      ),
    ).toBe(1);
    expect(leased).toBe(false);
  });
});
