import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { runCli } from '../src/cli.js';
import { baseArgv, onRequest, sendResult, startFakeGateway, stopFakeGateway, type FakeGateway } from './harness.js';

describe('CLI exposed ports', () => {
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

  it.each(['create', 'run'])('%s forwards repeated ports with unchanged guest resource limits', async (command) => {
    let payload: unknown;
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
      sendResult(socket, frame.id, { outcome: 'completed', exit_code: 0, stdout: [], stderr: [] }),
    );
    onRequest(gateway, 'sandbox_stop_lease', (frame, socket) => sendResult(socket, frame.id, { outcome: 'stopped' }));
    const args = [
      command,
      '--image',
      'images.example/guest:stable',
      '--guest',
      'darwin/arm64',
      '--execution-mode',
      'wasm',
      '--cpu-seconds',
      '60',
      '--memory-mib',
      '512',
      '--working-dir',
      '/tmp',
      '--port',
      '8080',
      '--port',
      '65535',
      ...(command === 'run' ? ['--', '/bin/probe'] : ['--json']),
    ];
    expect(await runCli(baseArgv(gateway, args))).toBe(0);
    expect(payload).toMatchObject({
      spec: {
        cpu_seconds: 60,
        memory_mib: 512,
        working_dir: '/tmp',
        exposed_ports: [8080, 65535],
        platform: { guest: { os: 'darwin', architecture: 'arm64', execution_mode: 'wasm' } },
      },
    });
  });

  for (const command of ['create', 'run']) {
    it.each([
      ['0'],
      ['65536'],
      ['1.5'],
      ['invalid'],
      ['8080', '8080'],
      Array.from({ length: 16 }, (_, index) => String(index + 1000)),
    ])(`${command} rejects invalid, duplicate or excess ports before connecting: %j`, async (...ports) => {
      let connected = false;
      gateway.wss.on('connection', () => {
        connected = true;
      });
      const args = [
        command,
        '--image',
        'images.example/guest:stable',
        ...ports.flatMap((port) => ['--port', port]),
        ...(command === 'run' ? ['--', '/bin/probe'] : []),
      ];
      expect(await runCli(baseArgv(gateway, args))).toBe(1);
      expect(connected).toBe(false);
    });
  }
});
