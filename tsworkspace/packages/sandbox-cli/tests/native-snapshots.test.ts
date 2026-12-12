import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { runCli } from '../src/cli.js';
import { baseArgv, onRequest, sendResult, startFakeGateway, stopFakeGateway, type FakeGateway } from './harness.js';

const reference = { provider: 'darwin_vm', id: 'worker-bound-snapshot', expires_at: 1900000000 };
const receipt = { reference, bytes: 16, clientState: { version: 1, sourceSandboxId: 'source', servers: [] } };
const CLIENT_STATE_LIMIT_BYTES = 64 * 1024;

function clientStateAtLimit(extraBytes = 0) {
  const args = Array.from({ length: 126 }, () => 'x'.repeat(512));
  const clientState = {
    ...receipt.clientState,
    servers: [
      {
        id: 'server',
        executionId: 'before',
        params: { cmd: 'serve', args, port: 3000, timeoutMs: 1000, preview: false },
        environmentKeys: [],
        overrideEnvironmentKeys: [],
        redactedEnvironmentKeys: [],
      },
    ],
  };
  const paddingIndex = args.push('') - 1;
  args[paddingIndex] = 'x'.repeat(
    CLIENT_STATE_LIMIT_BYTES + extraBytes - Buffer.byteLength(JSON.stringify(clientState)),
  );
  return clientState;
}

describe('CLI native snapshot lifecycle', () => {
  let gateway: FakeGateway;
  let directory: string;
  let path: string;
  let stdout: ReturnType<typeof vi.spyOn>;
  let stderr: ReturnType<typeof vi.spyOn>;
  beforeEach(async () => {
    gateway = await startFakeGateway();
    directory = await mkdtemp(join(tmpdir(), 'cli-snapshot-'));
    path = join(directory, 'receipt.json');
    await writeFile(path, JSON.stringify(receipt), { mode: 0o600 });
    stdout = vi.spyOn(process.stdout, 'write').mockImplementation(() => true);
    stderr = vi.spyOn(process.stderr, 'write').mockImplementation(() => true);
  });
  afterEach(async () => {
    stdout.mockRestore();
    stderr.mockRestore();
    await stopFakeGateway(gateway);
    await rm(directory, { recursive: true });
  });

  it('captures a native receipt only with explicit acceptance', async () => {
    let payload: unknown;
    onRequest(gateway, 'sandbox_snapshot_lease', (frame, socket) => {
      payload = frame.payload;
      sendResult(socket, frame.id, { outcome: 'created_native', receipt });
    });
    expect(await runCli(baseArgv(gateway, ['snapshots', 'create', 'source', '--accept-native', '--json']))).toBe(0);
    expect(payload).toEqual({ lease_id: 'source', accept_native: true });
    expect(JSON.parse(stdout.mock.calls.flat().join(''))).toEqual(receipt);
  });

  it.each(['unsupported', 'created_native'])('refuses a %s capture without native acceptance', async (outcome) => {
    onRequest(gateway, 'sandbox_snapshot_lease', (frame, socket) =>
      sendResult(socket, frame.id, outcome === 'unsupported' ? { outcome } : { outcome, receipt }),
    );
    expect(await runCli(baseArgv(gateway, ['snapshots', 'create', 'source']))).toBe(1);
  });

  it.each([false, true])(
    'restores a native receipt or bare reference (%s) with exact affinity and guest defaults',
    async (bare) => {
      await writeFile(path, JSON.stringify(bare ? reference : receipt));
      let payload: unknown;
      onRequest(gateway, 'sandbox_lease', (frame, socket) => {
        payload = frame.payload;
        sendResult(socket, frame.id, {
          lease_id: 'restored',
          provider: 'darwin_vm',
          sandbox_id: 'restored',
          evidence_subject: '',
          deadline: { secs_since_epoch: 2000, nanos_since_epoch: 0 },
        });
      });
      expect(await runCli(baseArgv(gateway, ['create', '--from-snapshot', path, '--json']))).toBe(0);
      expect(payload).toMatchObject({
        provider_pref: ['darwin_vm'],
        spec: {
          image: { kind: 'native_snapshot', reference },
          platform: { guest: { os: 'darwin', architecture: 'arm64' } },
        },
      });
    },
  );

  it.each(['wasm', 'native', 'emulated'])('preserves an explicit %s override when restoring', async (mode) => {
    let payload: unknown;
    onRequest(gateway, 'sandbox_lease', (frame, socket) => {
      payload = frame.payload;
      sendResult(socket, frame.id, {
        lease_id: 'restored',
        provider: 'darwin_vm',
        sandbox_id: 'restored',
        evidence_subject: '',
        deadline: { secs_since_epoch: 2000, nanos_since_epoch: 0 },
      });
    });
    expect(
      await runCli(
        baseArgv(gateway, [
          'create',
          '--from-snapshot',
          path,
          '--guest',
          'darwin/arm64',
          '--execution-mode',
          mode,
          '--provider',
          'darwin_vm',
        ]),
      ),
    ).toBe(0);
    expect(payload).toMatchObject({ spec: { platform: { guest: { execution_mode: mode } } } });
  });

  it('restores a snapshot with explicit resource limits and exposed ports', async () => {
    let payload: unknown;
    onRequest(gateway, 'sandbox_lease', (frame, socket) => {
      payload = frame.payload;
      sendResult(socket, frame.id, {
        lease_id: 'restored',
        provider: 'darwin_vm',
        sandbox_id: 'restored',
        evidence_subject: '',
        deadline: { secs_since_epoch: 2000, nanos_since_epoch: 0 },
      });
    });
    expect(
      await runCli(
        baseArgv(gateway, [
          'create',
          '--from-snapshot',
          path,
          '--cpu-seconds',
          '60',
          '--memory-mib',
          '512',
          '--working-dir',
          '/tmp',
          '--port',
          '8080',
        ]),
      ),
    ).toBe(0);
    expect(payload).toMatchObject({
      provider_pref: ['darwin_vm'],
      spec: {
        image: { kind: 'native_snapshot', reference },
        cpu_seconds: 60,
        memory_mib: 512,
        working_dir: '/tmp',
        exposed_ports: [8080],
        platform: { guest: { os: 'darwin', architecture: 'arm64' } },
      },
    });
  });

  it('refuses a snapshot restore into a managed workspace before reading the reservation or connecting', async () => {
    let connected = false;
    gateway.wss.on('connection', () => {
      connected = true;
    });
    expect(
      await runCli(
        baseArgv(gateway, [
          'create',
          '--from-snapshot',
          path,
          '--workspace-reservation',
          join(directory, 'absent.json'),
        ]),
      ),
    ).toBe(1);
    expect(connected).toBe(false);
    expect(stderr.mock.calls.flat().join('')).toContain(
      '--from-snapshot cannot be combined with --workspace-reservation',
    );
  });

  it.each(['deleted', 'not_found'])('reports native deletion outcome %s', async (outcome) => {
    let payload: unknown;
    onRequest(gateway, 'sandbox_native_snapshot_delete', (frame, socket) => {
      payload = frame.payload;
      sendResult(socket, frame.id, { outcome });
    });
    expect(await runCli(baseArgv(gateway, ['snapshots', 'delete', path, '--json']))).toBe(0);
    expect(payload).toEqual({ reference });
    expect(JSON.parse(stdout.mock.calls.flat().join(''))).toEqual({ deleted: outcome === 'deleted' });
  });

  it('surfaces unsupported native deletion', async () => {
    onRequest(gateway, 'sandbox_native_snapshot_delete', (frame, socket) =>
      sendResult(socket, frame.id, { outcome: 'unsupported' }),
    );
    expect(await runCli(baseArgv(gateway, ['snapshots', 'delete', path]))).toBe(1);
  });

  it('surfaces a denied capture and closes its connection', async () => {
    let closed: Promise<void> | undefined;
    onRequest(gateway, 'sandbox_snapshot_lease', (frame, socket) => {
      closed = new Promise((resolve) => socket.once('close', () => resolve()));
      socket.send(
        JSON.stringify({ kind: 'response', id: frame.id, error: { code: 'lease_denied', message: 'capture refused' } }),
      );
    });
    expect(await runCli(baseArgv(gateway, ['snapshots', 'create', 'source', '--accept-native']))).toBe(1);
    await closed;
  });

  it('deletes an OCI snapshot by digest without changing its format', async () => {
    const value = 'sha256:' + 'ab'.repeat(32);
    let payload: unknown;
    onRequest(gateway, 'sandbox_snapshot_delete', (frame, socket) => {
      payload = frame.payload;
      sendResult(socket, frame.id, { outcome: 'deleted' });
    });
    expect(await runCli(baseArgv(gateway, ['snapshots', 'delete', value, '--json']))).toBe(0);
    expect(payload).toEqual({ digest: value });
  });

  it('restores a snapshot receipt with a maximum-sized managed-server restart plan', async () => {
    const clientState = clientStateAtLimit();
    expect(Buffer.byteLength(JSON.stringify(clientState))).toBe(CLIENT_STATE_LIMIT_BYTES);
    await writeFile(path, `${JSON.stringify({ ...receipt, clientState }, null, 2)}\n`);
    let started = false;
    onRequest(gateway, 'sandbox_lease', (frame, socket) =>
      sendResult(socket, frame.id, {
        lease_id: 'restored',
        created: true,
        provider: 'darwin_vm',
        sandbox_id: 'restored',
        evidence_subject: '',
        deadline: { secs_since_epoch: 2000, nanos_since_epoch: 0 },
      }),
    );
    onRequest(gateway, 'sandbox_list_processes', (frame, socket) =>
      sendResult(socket, frame.id, { outcome: 'unsupported' }),
    );
    onRequest(gateway, 'sandbox_run_command', (frame, socket) => {
      started = true;
      sendResult(socket, frame.id, { outcome: 'started', execution_id: 'after' });
    });
    onRequest(gateway, 'sandbox_poll_command', (frame, socket) => sendResult(socket, frame.id, { outcome: 'running' }));
    onRequest(gateway, 'sandbox_wait_sandbox_ready', (frame, socket) =>
      sendResult(socket, frame.id, { outcome: 'ready' }),
    );
    expect(await runCli(baseArgv(gateway, ['create', '--from-snapshot', path]))).toBe(0);
    expect(started).toBe(true);
  });

  it('rejects restart state above the SDK limit before connecting', async () => {
    const clientState = clientStateAtLimit(1);
    await writeFile(path, JSON.stringify({ ...receipt, clientState }));
    const connected = vi.fn();
    gateway.wss.on('connection', connected);
    expect(await runCli(baseArgv(gateway, ['create', '--from-snapshot', path]))).toBe(1);
    expect(stderr.mock.calls.flat().join('')).toContain('invalid server restart state');
    expect(connected).not.toHaveBeenCalled();
  });

  it.each(['invalid', 'oversized', 'conflict', 'directory'])(
    'rejects %s snapshot input before connecting',
    async (kind) => {
      let requests = 0;
      gateway.wss.on('connection', () => {
        requests += 1;
      });
      if (kind === 'invalid') await writeFile(path, JSON.stringify({ provider: 'darwin_vm', id: '../unsafe' }));
      if (kind === 'oversized') await writeFile(path, JSON.stringify(reference).padEnd(512 * 1024 + 1));
      if (kind === 'directory') {
        await rm(path);
        await mkdir(path);
      }
      const args = ['create', '--from-snapshot', path, ...(kind === 'conflict' ? ['--image', 'example/guest'] : [])];
      expect(await runCli(baseArgv(gateway, args))).toBe(1);
      expect(requests).toBe(0);
      if (kind === 'directory') expect(stderr.mock.calls.flat().join('')).toContain('regular file');
      if (kind === 'oversized')
        expect(stderr.mock.calls.flat().join('')).toContain('snapshot JSON file exceeds 512 KiB');
    },
  );
});
