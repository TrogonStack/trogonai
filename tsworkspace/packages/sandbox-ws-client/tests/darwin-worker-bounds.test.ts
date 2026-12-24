import { describe, expect, it } from 'vitest';

import {
  DARWIN_WORKER_CPU_SECONDS,
  DARWIN_WORKER_MEMORY_MIB,
  DARWIN_WORKER_NETWORK_POLICY,
  DARWIN_WORKER_WORKING_DIR,
  darwinWorkerCreateCliFlags,
  darwinWorkerSpec,
} from '../acceptance/darwin-worker-bounds.mjs';
import { MemorySandboxClient, Sandbox, tenantId } from '../src/index.ts';
import type { CreateSandboxOptions, LeaseRequest } from '../src/index.ts';

const tenant = tenantId('acme');
const image = { registry: 'images.example', repository: 'guest', digest: 'sha256:' + 'ab'.repeat(32) };
const receipt = { reference: { provider: 'darwin_vm' as const, id: 'disk-snapshot' }, bytes: 16 };
const wasmGuest = { os: 'darwin', architecture: 'arm64', execution_mode: 'wasm' } as const;

async function leased(work: (client: MemorySandboxClient) => Promise<unknown>): Promise<LeaseRequest> {
  const client = new MemorySandboxClient();
  let seen: LeaseRequest | undefined;
  const lease = client.lease.bind(client);
  client.lease = async (request) => {
    seen = request;
    return lease({
      ...request,
      provider_pref: ['mock'],
      spec: {
        ...request.spec,
        platform: undefined,
        image: { kind: 'registry', reference: { registry: '', repository: 'fixture' } },
      },
    });
  };
  await work(client);
  return seen!;
}

describe('Darwin worker bounded resource selection', () => {
  it('keeps Wasm create requests at 60 CPU seconds, 512 MiB, /tmp, explicit guest, and network deny', async () => {
    const request = await leased((client) =>
      Sandbox.create(client, {
        tenant,
        guest: wasmGuest,
        spec: darwinWorkerSpec(image),
        networkPolicy: DARWIN_WORKER_NETWORK_POLICY,
      }),
    );

    expect(request.spec.cpu_seconds).toBe(DARWIN_WORKER_CPU_SECONDS);
    expect(request.spec.memory_mib).toBe(DARWIN_WORKER_MEMORY_MIB);
    expect(request.spec.working_dir).toBe(DARWIN_WORKER_WORKING_DIR);
    expect(request.spec.network_policy).toBe('deny_all');
    expect(request.spec.platform?.guest).toEqual(wasmGuest);
  });

  it('restores with the same bounded resources instead of the 3600 CPU default', async () => {
    const bounded = await leased((client) =>
      Sandbox.fromSnapshot(client, receipt, {
        tenant,
        guest: wasmGuest,
        spec: darwinWorkerSpec(image),
        networkPolicy: DARWIN_WORKER_NETWORK_POLICY,
      } satisfies Omit<CreateSandboxOptions, 'fromSnapshot' | 'image'>),
    );
    expect(bounded.spec.cpu_seconds).toBe(60);
    expect(bounded.spec.memory_mib).toBe(512);
    expect(bounded.spec.working_dir).toBe('/tmp');
    expect(bounded.spec.network_policy).toBe('deny_all');
    expect(bounded.spec.platform?.guest).toEqual(wasmGuest);
    expect(bounded.spec.image).toEqual({ kind: 'native_snapshot', reference: receipt.reference });

    const unbounded = await leased((client) =>
      Sandbox.fromSnapshot(client, receipt, {
        tenant,
        guest: wasmGuest,
        networkPolicy: DARWIN_WORKER_NETWORK_POLICY,
      }),
    );
    expect(unbounded.spec.cpu_seconds).toBe(3600);
    expect(unbounded.spec.working_dir).toBeUndefined();
  });

  it('exposes CLI create flags that pin the same CPU, memory, and working dir', () => {
    expect(darwinWorkerCreateCliFlags()).toEqual([
      '--cpu-seconds',
      '60',
      '--memory-mib',
      '512',
      '--working-dir',
      '/tmp',
    ]);
  });
});
