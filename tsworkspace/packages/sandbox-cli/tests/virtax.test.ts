import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { runCli } from '../src/cli.js';
import { baseArgv, onRequest, sendResult, startFakeGateway, stopFakeGateway, type FakeGateway } from './harness.js';

describe('Virtax CLI options', () => {
  let gateway: FakeGateway;
  let dir: string;

  beforeEach(async () => {
    dir = await mkdtemp(join(tmpdir(), 'sandbox-virtax-'));
    gateway = await startFakeGateway();
    vi.spyOn(process.stdout, 'write').mockImplementation(() => true);
    vi.spyOn(process.stderr, 'write').mockImplementation(() => true);
  });

  afterEach(async () => {
    vi.restoreAllMocks();
    await stopFakeGateway(gateway);
    await rm(dir, { recursive: true, force: true });
  });

  it.each(['create', 'run'])('maps %s options including an approved network profile', async (verb) => {
    const path = join(dir, 'options.json');
    const options = { profile: 'builder', command: ['/bin/sleep'], args: ['240'], most_cpus: 4 };
    await writeFile(path, JSON.stringify(options));
    let request: unknown;
    let command: unknown;
    onRequest(gateway, 'sandbox_lease', (frame, socket) => {
      request = frame.payload;
      sendResult(socket, frame.id, {
        lease_id: 'vm',
        provider: 'virtax',
        sandbox_id: 'vm',
        evidence_subject: '',
        deadline: { secs_since_epoch: 2000, nanos_since_epoch: 0 },
      });
    });
    onRequest(gateway, 'sandbox_run_command', (frame, socket) => {
      command = frame.payload;
      sendResult(socket, frame.id, { outcome: 'completed', exit_code: 0, stdout: [], stderr: [] });
    });
    onRequest(gateway, 'sandbox_delete_lease', (frame, socket) =>
      sendResult(socket, frame.id, { outcome: 'deleted', lease_id: 'vm' }),
    );
    const args = [
      verb,
      '--image',
      'images.example/guest:test',
      '--provider',
      'virtax',
      '--virtax-options',
      path,
      '--network-policy',
      'allow-all',
      '--vcpus',
      '2',
      '--memory-mib',
      '768',
      '--working-dir',
      '/tmp',
      '--env',
      'MODE=boot',
      ...(verb === 'create' ? ['--user', 'worker'] : ['--lease-user', 'worker', '--user', 'probe', '--', 'id']),
    ];
    expect(await runCli(baseArgv(gateway, args))).toBe(0);
    expect(request).toMatchObject({
      provider_pref: ['virtax'],
      persistent: false,
      native: { virtax: options },
      spec: {
        boot_mode: 'entrypoint_default',
        network_policy: 'allow_all',
        retention: { snapshots: false },
        vcpu_millis: 2000,
        memory_mib: 768,
        working_dir: '/tmp',
        user: 'worker',
        env: { MODE: 'boot' },
      },
    });
    if (verb === 'run') expect(command).toMatchObject({ command: ['id'], run_as_user: 'probe' });
  });

  it('only enables the broker capture policy when explicitly requesting suspend support', async () => {
    let request: unknown;
    onRequest(gateway, 'sandbox_lease', (frame, socket) => {
      request = frame.payload;
      sendResult(socket, frame.id, {
        lease_id: 'vm',
        provider: 'virtax',
        sandbox_id: 'vm',
        evidence_subject: '',
        deadline: { secs_since_epoch: 2000, nanos_since_epoch: 0 },
      });
    });
    const args = ['create', '--image', 'guest', '--provider', 'virtax', '--allow-suspend', '--no-monitoring'];
    expect(await runCli(baseArgv(gateway, args))).toBe(0);
    expect(request).toMatchObject({
      persistent: false,
      spec: { retention: { snapshots: true, monitoring: false } },
      required_capabilities: { needs_suspend: 'memory' },
    });
  });

  it('prevents suspend from overriding an explicit refusal of captures', async () => {
    const fetch = vi.spyOn(globalThis, 'fetch');
    const args = ['create', '--image', 'guest', '--provider', 'virtax', '--allow-suspend', '--no-snapshots'];
    expect(await runCli(baseArgv(gateway, args))).toBe(1);
    expect(fetch).not.toHaveBeenCalled();
  });

  it.each([
    ['mock', '{}'],
    ['virtax', '{"nets":["unapproved"]}'],
    ['virtax', '{'],
    ['virtax', ' '.repeat(512 * 1024 + 1)],
  ])('refuses invalid input for %s before connecting', async (provider, contents) => {
    const path = join(dir, 'invalid.json');
    await writeFile(path, contents);
    const fetch = vi.spyOn(globalThis, 'fetch');
    expect(
      await runCli(baseArgv(gateway, ['create', '--image', 'guest', '--provider', provider, '--virtax-options', path])),
    ).toBe(1);
    expect(fetch).not.toHaveBeenCalled();
  });
});
