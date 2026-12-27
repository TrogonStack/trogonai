import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import type { WsFrame } from '@trogonai/sandbox-ws-client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { runCli } from '../src/cli.js';
import { baseArgv, onRequest, sendResult, startFakeGateway, stopFakeGateway, type FakeGateway } from './harness.js';

const reservation = {
  id: '321e4567-e89b-42d3-a456-426614174000',
  path: '/srv/workspaces/slot-01',
  commit: 'a'.repeat(40),
  branch: 'workspace-proof',
};

describe('sandbox create', () => {
  let gateway: FakeGateway;
  let stdoutSpy: ReturnType<typeof vi.spyOn>;
  let stderrSpy: ReturnType<typeof vi.spyOn>;
  let reservationDir: string | undefined;

  async function reservationFile(contents: string): Promise<string> {
    reservationDir = await mkdtemp(join(tmpdir(), 'sandbox-cli-reservation-'));
    const file = join(reservationDir, 'reservation.json');
    await writeFile(file, contents);
    return file;
  }

  beforeEach(async () => {
    gateway = await startFakeGateway();
    stdoutSpy = vi.spyOn(process.stdout, 'write').mockImplementation(() => true);
    stderrSpy = vi.spyOn(process.stderr, 'write').mockImplementation(() => true);
  });

  afterEach(async () => {
    stdoutSpy.mockRestore();
    stderrSpy.mockRestore();
    await stopFakeGateway(gateway);
    if (reservationDir !== undefined) {
      await rm(reservationDir, { recursive: true, force: true });
      reservationDir = undefined;
    }
  });

  it('constructs a sandbox_lease frame matching the parsed image, tags, and env', async () => {
    let received: Extract<WsFrame, { kind: 'request' }> | undefined;
    onRequest(gateway, 'sandbox_lease', (frame, socket) => {
      received = frame;
      sendResult(socket, frame.id, {
        lease_id: 'lease-created',
        provider: 'mock',
        sandbox_id: 'sandbox-1',
        evidence_subject: 'evidence.subject',
        deadline: { secs_since_epoch: 2000, nanos_since_epoch: 0 },
      });
    });

    const exitCode = await runCli(
      baseArgv(gateway, [
        'create',
        '--image',
        'docker.io/library/alpine:latest',
        '--tag',
        'env=test',
        '--tag',
        'team=platform',
        '--env',
        'FOO=bar',
        '--timeout',
        '5000',
        '--json',
      ]),
    );

    expect(exitCode).toBe(0);
    expect(received?.tool).toBe('sandbox_lease');
    const payload = received?.payload as {
      tenant: string;
      spec: { image: unknown; env: Record<string, string>; workspace: unknown };
      ttl_seconds: number;
      tags: Record<string, string>;
    };
    expect(payload.tenant).toBe('tenant-a');
    expect(payload.spec.image).toEqual({
      kind: 'registry',
      reference: { registry: 'docker.io', repository: 'library/alpine', tag: 'latest' },
    });
    expect(payload.spec.env).toEqual({ FOO: 'bar' });
    expect(payload.spec.workspace).toEqual({ empty: {} });
    expect(payload.ttl_seconds).toBe(5);
    expect(payload.tags).toEqual({ env: 'test', team: 'platform', client: 'sandbox-ws-client' });

    const printed = stdoutSpy.mock.calls.map((call: unknown[]) => call[0]).join('');
    expect(printed).toContain('lease-created');
  });

  it('routes native Darwin with the pinned image and Metal acceleration', async () => {
    let payload: unknown;
    onRequest(gateway, 'sandbox_lease', (frame, socket) => {
      payload = frame.payload;
      sendResult(socket, frame.id, {
        lease_id: 'darwin-test',
        provider: 'darwin_vm',
        sandbox_id: 'darwin-test',
        evidence_subject: 'sandbox.evidence.darwin-test.>',
        deadline: { secs_since_epoch: 1000, nanos_since_epoch: 0 },
      });
    });
    const digest = 'sha256:' + 'ab'.repeat(32);
    expect(
      await runCli(
        baseArgv(gateway, [
          'create',
          '--image',
          'images.example/guest:test@' + digest,
          '--guest',
          'darwin/arm64',
          '--execution-mode',
          'native',
          '--accelerator',
          'metal',
          '--json',
        ]),
      ),
    ).toBe(0);
    expect(payload).toMatchObject({
      provider_pref: ['darwin_vm'],
      spec: {
        image: { reference: { registry: 'images.example', repository: 'guest', tag: 'test', digest } },
        platform: { guest: { os: 'darwin', architecture: 'arm64', execution_mode: 'native', accelerator: 'metal' } },
      },
    });
  });

  it('requests a Docker Sandboxes lease from an OCI image', async () => {
    let payload: unknown;
    onRequest(gateway, 'sandbox_lease', (frame, socket) => {
      payload = frame.payload;
      sendResult(socket, frame.id, {
        lease_id: 'docker-sandboxes-test',
        provider: 'docker_sandboxes',
        sandbox_id: 'docker-sandboxes-test',
        evidence_subject: 'sandbox.evidence.docker-sandboxes-test.>',
        deadline: { secs_since_epoch: 1000, nanos_since_epoch: 0 },
      });
    });

    const exitCode = await runCli(
      baseArgv(gateway, [
        'create',
        '--image',
        'docker.io/library/ubuntu:24.04',
        '--provider',
        'docker_sandboxes',
        '--json',
      ]),
    );

    expect(exitCode).toBe(0);
    expect(payload).toMatchObject({
      provider_pref: ['docker_sandboxes'],
      tags: { client: 'sandbox-ws-client' },
      spec: {
        image: { kind: 'registry', reference: { registry: 'docker.io', repository: 'library/ubuntu', tag: '24.04' } },
      },
    });
  });

  it('sends an InstaBox template without OCI registry or tag defaults', async () => {
    let payload: unknown;
    onRequest(gateway, 'sandbox_lease', (frame, socket) => {
      payload = frame.payload;
      sendResult(socket, frame.id, {
        lease_id: 'instabox-test',
        provider: 'instabox',
        sandbox_id: 'instabox-test',
        evidence_subject: 'sandbox.evidence.instabox-test.>',
        deadline: { secs_since_epoch: 1000, nanos_since_epoch: 0 },
      });
    });

    const exitCode = await runCli(
      baseArgv(gateway, ['create', '--image', 'agent-browser', '--provider', 'instabox', '--json']),
    );

    expect(exitCode).toBe(0);
    expect(payload).toMatchObject({ provider_pref: ['instabox'] });
    const spec = (payload as { spec: { image: unknown } }).spec;
    expect(spec.image).toEqual({
      kind: 'registry',
      reference: { registry: '', repository: 'agent-browser' },
    });
  });

  it('sends a Celesto configured template with the Micro memory default', async () => {
    let payload: unknown;
    onRequest(gateway, 'sandbox_lease', (frame, socket) => {
      payload = frame.payload;
      sendResult(socket, frame.id, {
        lease_id: 'celesto-test',
        provider: 'celesto',
        sandbox_id: 'celesto-test',
        evidence_subject: 'sandbox.evidence.celesto-test.>',
        deadline: { secs_since_epoch: 1000, nanos_since_epoch: 0 },
      });
    });

    const exitCode = await runCli(
      baseArgv(gateway, ['create', '--image', 'scratch', '--provider', 'celesto', '--json']),
    );

    expect(exitCode).toBe(0);
    expect(payload).toMatchObject({
      provider_pref: ['celesto'],
      persistent: false,
      spec: {
        image: { kind: 'registry', reference: { registry: '', repository: 'scratch' } },
        memory_mib: 1908,
      },
    });
  });

  it.each([3815, 7630, 15259, 30518])('passes explicit Celesto memory %i MiB', async (memoryMib) => {
    let payload: unknown;
    onRequest(gateway, 'sandbox_lease', (frame, socket) => {
      payload = frame.payload;
      sendResult(socket, frame.id, {
        lease_id: 'celesto-test',
        provider: 'celesto',
        sandbox_id: 'celesto-test',
        evidence_subject: 'sandbox.evidence.celesto-test.>',
        deadline: { secs_since_epoch: 1000, nanos_since_epoch: 0 },
      });
    });

    const exitCode = await runCli(
      baseArgv(gateway, [
        'create',
        '--image',
        'scratch',
        '--provider',
        'celesto',
        '--memory-mib',
        String(memoryMib),
        '--json',
      ]),
    );

    expect(exitCode).toBe(0);
    expect(payload).toMatchObject({ provider_pref: ['celesto'], spec: { memory_mib: memoryMib } });
  });

  it('sends wasmkernel as the only provider when it is named', async () => {
    let payload: unknown;
    onRequest(gateway, 'sandbox_lease', (frame, socket) => {
      payload = frame.payload;
      sendResult(socket, frame.id, {
        lease_id: 'wasmkernel-test',
        provider: 'wasmkernel',
        sandbox_id: 'wasmkernel-test',
        evidence_subject: 'sandbox.evidence.wasmkernel-test.>',
        deadline: { secs_since_epoch: 1000, nanos_since_epoch: 0 },
      });
    });

    const exitCode = await runCli(
      baseArgv(gateway, ['create', '--image', 'alpine:3.22', '--provider', 'wasmkernel', '--json']),
    );

    expect(exitCode).toBe(0);
    expect(payload).toMatchObject({ provider_pref: ['wasmkernel'] });
    // The worker compares the whole name with the operator's, so nothing is added to it.
    expect(JSON.stringify(payload)).toContain('"reference":{"registry":"","repository":"alpine:3.22"}');
  });

  it('requests a Virtax VM without networking or persistence', async () => {
    let payload: unknown;
    onRequest(gateway, 'sandbox_lease', (frame, socket) => {
      payload = frame.payload;
      sendResult(socket, frame.id, {
        lease_id: 'virtax-test',
        provider: 'virtax',
        sandbox_id: 'virtax-test',
        evidence_subject: 'sandbox.evidence.virtax-test.>',
        deadline: { secs_since_epoch: 1000, nanos_since_epoch: 0 },
      });
    });

    const exitCode = await runCli(
      baseArgv(gateway, ['create', '--image', 'docker.io/library/busybox:1.37', '--provider', 'virtax', '--json']),
    );

    expect(exitCode).toBe(0);
    expect(payload).toMatchObject({
      provider_pref: ['virtax'],
      persistent: false,
      spec: {
        network_policy: 'deny_all',
        retention: { monitoring: true, snapshots: false },
        image: { kind: 'registry', reference: { registry: 'docker.io', repository: 'library/busybox', tag: '1.37' } },
      },
    });
  });

  it('refuses open networking on Virtax before issuing a lease', async () => {
    const requested = vi.fn();
    onRequest(gateway, 'sandbox_lease', requested);
    const exitCode = await runCli(
      baseArgv(gateway, ['create', '--image', 'busybox', '--provider', 'virtax', '--network-policy', 'allow-all']),
    );

    expect(exitCode).toBe(1);
    expect(requested).not.toHaveBeenCalled();
    expect(stderrSpy.mock.calls.flat().join('')).toContain('--provider virtax requires --network-policy deny-all');
  });

  it.each(['celesto', 'virtax', 'wasmkernel'])('refuses %s as an implicit alternate provider', async (provider) => {
    const requested = vi.fn();
    onRequest(gateway, 'sandbox_lease', requested);

    const exitCode = await runCli(
      baseArgv(gateway, ['create', '--image', 'scratch', '--provider', provider, '--provider', 'local_docker']),
    );

    expect(exitCode).toBe(1);
    expect(requested).not.toHaveBeenCalled();
    expect(stderrSpy.mock.calls.flat().join('')).toContain(`--provider ${provider} cannot be combined`);
  });

  it('rejects memory that does not match a configured Celesto size', async () => {
    const requested = vi.fn();
    onRequest(gateway, 'sandbox_lease', requested);

    const exitCode = await runCli(
      baseArgv(gateway, ['create', '--image', 'scratch', '--provider', 'celesto', '--memory-mib', '2048']),
    );

    expect(exitCode).toBe(1);
    expect(requested).not.toHaveBeenCalled();
    expect(stderrSpy.mock.calls.flat().join('')).toContain('expected one of 1908, 3815, 7630, 15259, 30518');
  });

  it.each([
    {
      name: 'networking denied',
      flags: [],
      policy: 'deny_all',
    },
    {
      name: 'only the pinned model relay allowed',
      flags: ['--darwin-model-relay'],
      policy: {
        user_defined: {
          rules: [],
          allow_ranges: ['192.0.2.1:8180'],
          deny_ranges: [],
          opaque_tunnels: 'allow',
        },
      },
    },
    {
      name: 'only Git fetch allowed',
      flags: ['--darwin-git-fetch-relay'],
      policy: {
        user_defined: {
          rules: [],
          allow_ranges: ['192.0.2.1:8181'],
          deny_ranges: [],
          opaque_tunnels: 'allow',
        },
      },
    },
    {
      name: 'only Git push allowed',
      flags: ['--darwin-git-push-relay'],
      policy: {
        user_defined: {
          rules: [],
          allow_ranges: ['192.0.2.1:8182'],
          deny_ranges: [],
          opaque_tunnels: 'allow',
        },
      },
    },
    {
      name: 'all three opt-in relays allowed',
      flags: ['--darwin-model-relay', '--darwin-git-fetch-relay', '--darwin-git-push-relay'],
      policy: {
        user_defined: {
          rules: [],
          allow_ranges: ['192.0.2.1:8180', '192.0.2.1:8181', '192.0.2.1:8182'],
          deny_ranges: [],
          opaque_tunnels: 'allow',
        },
      },
    },
  ])('creates a managed Darwin lease with $name', async ({ flags, policy }) => {
    let payload: unknown;
    onRequest(gateway, 'sandbox_lease', (frame, socket) => {
      payload = frame.payload;
      sendResult(socket, frame.id, {
        lease_id: 'darwin-test',
        provider: 'darwin_vm',
        sandbox_id: 'darwin-test',
        evidence_subject: 'sandbox.evidence.darwin-test.>',
        deadline: { secs_since_epoch: 1000, nanos_since_epoch: 0 },
      });
    });
    const file = await reservationFile(JSON.stringify(reservation));
    const exitCode = await runCli(
      baseArgv(gateway, [
        'create',
        '--image',
        'images.example/guest:test',
        '--workspace-reservation',
        file,
        '--json',
        ...flags,
      ]),
    );

    expect(exitCode).toBe(0);
    expect(payload).toMatchObject({
      provider_pref: ['darwin_vm'],
      idempotency_key: reservation.id,
      persistent: false,
      spec: {
        platform: { guest: { os: 'darwin', architecture: 'arm64', execution_mode: 'native' } },
        workspace: { host_mount: { path: reservation.path, readonly: false } },
        working_dir: '/workspace',
        network_policy: policy,
        retention: { monitoring: true, snapshots: false },
      },
    });
    expect(payload).not.toHaveProperty('name');
    const printed = stdoutSpy.mock.calls.map((call: unknown[]) => call[0]).join('');
    expect(printed).toContain('darwin-test');
    expect(printed).not.toContain(reservation.id);
  });

  it.each([
    { flags: ['--guest', 'linux/arm64'], detail: 'requires a native darwin/arm64 guest' },
    {
      flags: ['--guest', 'darwin/arm64', '--provider', 'local_docker'],
      detail: 'requires a native darwin/arm64 guest',
    },
    {
      flags: ['--guest', 'darwin/arm64', '--network-policy', 'deny-all'],
      detail: 'cannot be combined with --network-policy',
    },
  ])('rejects the model relay alongside $flags before leasing', async ({ flags, detail }) => {
    const requested = vi.fn();
    onRequest(gateway, 'sandbox_lease', requested);
    expect(
      await runCli(
        baseArgv(gateway, ['create', '--image', 'images.example/guest:test', '--darwin-model-relay', ...flags]),
      ),
    ).toBe(1);
    expect(requested).not.toHaveBeenCalled();
    const printed = stderrSpy.mock.calls.map((call: unknown[]) => call[0]).join('');
    expect(printed).toContain(detail);
  });

  it('rejects the Git relay without a workspace reservation', async () => {
    const requested = vi.fn();
    onRequest(gateway, 'sandbox_lease', requested);
    expect(
      await runCli(
        baseArgv(gateway, [
          'create',
          '--image',
          'images.example/guest:test',
          '--guest',
          'darwin/arm64',
          '--darwin-git-push-relay',
        ]),
      ),
    ).toBe(1);
    expect(requested).not.toHaveBeenCalled();
    expect(stderrSpy.mock.calls.flat().join('')).toContain('require --workspace-reservation');
  });

  it.each([
    ['--name', 'named-workspace', 'cannot be combined with --name'],
    ['--provider', 'local_docker', 'requires the darwin_vm provider'],
    ['--guest', 'linux/arm64', 'requires a native darwin/arm64 guest'],
    ['--execution-mode', 'emulated', 'requires a native darwin/arm64 guest'],
    ['--network-policy', 'allow-all', 'requires --network-policy deny-all'],
  ])('rejects a managed workspace with %s %s', async (flag, value, message) => {
    const requested = vi.fn();
    onRequest(gateway, 'sandbox_lease', requested);
    const file = await reservationFile(JSON.stringify(reservation));
    const exitCode = await runCli(
      baseArgv(gateway, [
        'create',
        '--image',
        'images.example/guest:test',
        '--workspace-reservation',
        file,
        flag,
        value,
      ]),
    );

    expect(exitCode).toBe(1);
    expect(requested).not.toHaveBeenCalled();
    const printed = stderrSpy.mock.calls.map((call: unknown[]) => call[0]).join('');
    expect(printed).toContain(message);
  });

  it('rejects a malformed reservation without printing its contents', async () => {
    const requested = vi.fn();
    onRequest(gateway, 'sandbox_lease', requested);
    const file = await reservationFile(JSON.stringify({ ...reservation, path: 'relative/slot-01' }));
    const exitCode = await runCli(
      baseArgv(gateway, ['create', '--image', 'images.example/guest:test', '--workspace-reservation', file]),
    );

    expect(exitCode).toBe(1);
    expect(requested).not.toHaveBeenCalled();
    const printed = stderrSpy.mock.calls.map((call: unknown[]) => call[0]).join('');
    expect(printed).toContain('must contain a workspace slot reservation');
    expect(printed).not.toContain(reservation.id);
  });

  it('prints a JSON receipt for the exact deleted lease', async () => {
    const serviceLease = 'darwin-test';
    let payload: unknown;
    onRequest(gateway, 'sandbox_delete_lease', (frame, socket) => {
      payload = frame.payload;
      sendResult(socket, frame.id, { outcome: 'deleted' });
    });
    expect(await runCli(baseArgv(gateway, ['remove', serviceLease, '--json']))).toBe(0);
    expect(payload).toEqual({ lease_id: serviceLease });
    const printed = stdoutSpy.mock.calls.map((call: unknown[]) => call[0]).join('');
    expect(JSON.parse(printed)).toEqual({ lease_id: serviceLease, outcome: 'deleted' });
  });

  it('does not print a deletion receipt for an unconfirmed outcome', async () => {
    onRequest(gateway, 'sandbox_delete_lease', (frame, socket) => {
      sendResult(socket, frame.id, { outcome: 'pending' });
    });
    expect(await runCli(baseArgv(gateway, ['remove', 'darwin-test', '--json']))).toBe(1);
    expect(stdoutSpy).not.toHaveBeenCalled();
  });

  it('confirms a managed delete against the reservation used to create the lease', async () => {
    const leaseId = 'darwin-test';
    const file = await reservationFile(JSON.stringify(reservation));
    let payload: unknown;
    onRequest(gateway, 'sandbox_delete_lease', (frame, socket) => {
      payload = frame.payload;
      sendResult(socket, frame.id, { lease_id: leaseId, outcome: 'deleted' });
    });
    expect(await runCli(baseArgv(gateway, ['remove', leaseId, '--workspace-reservation', file, '--json']))).toBe(0);
    expect(payload).toEqual({ lease_id: leaseId, creation_key: reservation.id });
    const printed = stdoutSpy.mock.calls.map((call: unknown[]) => call[0]).join('');
    expect(JSON.parse(printed)).toEqual({ lease_id: leaseId, outcome: 'deleted' });
  });

  it('recovers the deletion receipt by reservation when the create did not return a lease ID', async () => {
    const leaseId = 'darwin-test';
    const file = await reservationFile(JSON.stringify(reservation));
    let payload: unknown;
    onRequest(gateway, 'sandbox_delete_lease', (frame, socket) => {
      payload = frame.payload;
      sendResult(socket, frame.id, { lease_id: leaseId, outcome: 'deleted' });
    });
    expect(await runCli(baseArgv(gateway, ['remove', '--workspace-reservation', file, '--json']))).toBe(0);
    expect(payload).toEqual({ creation_key: reservation.id, workspace_path: reservation.path });
    const printed = stdoutSpy.mock.calls.map((call: unknown[]) => call[0]).join('');
    expect(JSON.parse(printed)).toEqual({ lease_id: leaseId, outcome: 'deleted' });
  });

  it('keeps a reservation-only removal unconfirmed when the reply has no lease ID', async () => {
    const file = await reservationFile(JSON.stringify(reservation));
    onRequest(gateway, 'sandbox_delete_lease', (frame, socket) => sendResult(socket, frame.id, { outcome: 'deleted' }));
    expect(await runCli(baseArgv(gateway, ['remove', '--workspace-reservation', file, '--json']))).toBe(1);
    expect(stdoutSpy).not.toHaveBeenCalled();
  });

  it.each([{ outcome: 'deleted' }, { lease_id: 'different-lease', outcome: 'deleted' }])(
    'rejects a managed delete reply without exact confirmation: %j',
    async (reply) => {
      const file = await reservationFile(JSON.stringify(reservation));
      onRequest(gateway, 'sandbox_delete_lease', (frame, socket) => sendResult(socket, frame.id, reply));
      expect(
        await runCli(baseArgv(gateway, ['remove', 'darwin-test', '--workspace-reservation', file, '--json'])),
      ).toBe(1);
      expect(stdoutSpy).not.toHaveBeenCalled();
    },
  );

  it.each(['wasm', 'native', 'emulated'] as const)(
    'routes Darwin %s with the pinned image and requested acceleration',
    async (mode) => {
      let payload: unknown;
      onRequest(gateway, 'sandbox_lease', (frame, socket) => {
        payload = frame.payload;
        sendResult(socket, frame.id, {
          lease_id: 'darwin-test',
          capabilities: mode === 'wasm' ? ['cpu_time_limit'] : [],
          provider: 'darwin_vm',
          sandbox_id: 'darwin-test',
          evidence_subject: 'sandbox.evidence.darwin-test.>',
          deadline: { secs_since_epoch: 1000, nanos_since_epoch: 0 },
        });
      });
      const digest = 'sha256:' + 'ab'.repeat(32);
      const code = await runCli(
        baseArgv(gateway, [
          'create',
          '--image',
          'images.example/guest:test@' + digest,
          '--guest',
          'darwin/arm64',
          '--execution-mode',
          mode,
          ...(mode === 'native' ? ['--accelerator', 'metal'] : []),
          ...(mode === 'wasm' ? ['--require-cpu-time-limit'] : []),
          '--json',
        ]),
      );
      expect(code).toBe(0);
      expect(payload).toMatchObject({
        provider_pref: ['darwin_vm'],
        ...(mode === 'wasm' ? { required_capabilities: { needs_cpu_time_limit: true } } : {}),
        spec: {
          image: { reference: { registry: 'images.example', repository: 'guest', tag: 'test', digest } },
          platform: {
            guest: {
              os: 'darwin',
              architecture: 'arm64',
              execution_mode: mode,
              ...(mode === 'native' ? { accelerator: 'metal' } : {}),
            },
          },
        },
      });
    },
  );

  it('sends retention toggles for --no-monitoring and --no-snapshots', async () => {
    const specs: unknown[] = [];
    onRequest(gateway, 'sandbox_lease', (frame, socket) => {
      specs.push((frame.payload as { spec: unknown }).spec);
      sendResult(socket, frame.id, {
        lease_id: 'lease-created',
        provider: 'mock',
        sandbox_id: 'sandbox-1',
        evidence_subject: 'evidence.subject',
        deadline: { secs_since_epoch: 2000, nanos_since_epoch: 0 },
      });
    });

    const image = ['create', '--image', 'docker.io/library/alpine:latest', '--json'];
    expect(await runCli(baseArgv(gateway, image))).toBe(0);
    expect(await runCli(baseArgv(gateway, [...image, '--no-monitoring', '--no-snapshots']))).toBe(0);

    expect((specs[0] as { retention?: unknown }).retention).toBeUndefined();
    expect((specs[1] as { retention?: unknown }).retention).toEqual({ monitoring: false, snapshots: false });
  });

  it('rejects more than 5 tags before contacting the gateway', async () => {
    let sawRequest = false;
    onRequest(gateway, 'sandbox_lease', () => {
      sawRequest = true;
    });

    const exitCode = await runCli(
      baseArgv(gateway, [
        'create',
        '--image',
        'alpine',
        '--tag',
        'a=1',
        '--tag',
        'b=2',
        '--tag',
        'c=3',
        '--tag',
        'd=4',
        '--tag',
        'e=5',
        '--tag',
        'f=6',
      ]),
    );

    expect(exitCode).toBe(1);
    expect(sawRequest).toBe(false);
    const printedErr = stderrSpy.mock.calls.map((call: unknown[]) => call[0]).join('');
    expect(printedErr).toContain('too many tags');
  });

  it('defaults the registry to docker.io when the image has no registry-looking prefix', async () => {
    let received: Extract<WsFrame, { kind: 'request' }> | undefined;
    onRequest(gateway, 'sandbox_lease', (frame, socket) => {
      received = frame;
      sendResult(socket, frame.id, {
        lease_id: 'lease-2',
        provider: 'mock',
        sandbox_id: 'sandbox-2',
        evidence_subject: 'evidence.subject',
        deadline: { secs_since_epoch: 1000, nanos_since_epoch: 0 },
      });
    });

    const exitCode = await runCli(baseArgv(gateway, ['create', '--image', 'alpine:3.20']));
    expect(exitCode).toBe(0);
    const payload = received?.payload as {
      spec: { image: { reference: { registry: string; repository: string; tag: string } } };
    };
    expect(payload.spec.image.reference).toEqual({ registry: 'docker.io', repository: 'alpine', tag: '3.20' });
  });
});
