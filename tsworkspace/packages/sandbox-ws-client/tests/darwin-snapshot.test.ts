import { describe, expect, it } from 'vitest';

import { MemorySandboxClient, Sandbox, tenantId } from '../src/index.ts';
import type { CreateSandboxOptions, GuestTarget, LeaseRequest } from '../src/index.ts';

const tenant = tenantId('acme');
const receipt = { reference: { provider: 'darwin_vm' as const, id: 'disk-snapshot' }, bytes: 16 };

async function restore(
  options: Omit<CreateSandboxOptions, 'tenant' | 'fromSnapshot' | 'image'> = {},
  wasmOnly = false,
) {
  const client = new MemorySandboxClient();
  const requests: LeaseRequest[] = [];
  const lease = client.lease.bind(client);
  client.lease = async (request) => {
    requests.push(request);
    if (wasmOnly && request.spec.platform?.guest?.execution_mode === 'native') {
      throw new Error('native mode rejected by wasm-only provider');
    }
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
  const sandbox = await Sandbox.fromSnapshot(client, receipt, { tenant, ...options });
  return { sandbox, request: requests[0]! };
}

describe('Darwin snapshot guest selection', () => {
  it('restores on a Wasm-only provider when no execution mode is requested', async () => {
    const { sandbox, request } = await restore({}, true);
    expect(sandbox).toBeInstanceOf(Sandbox);
    expect(request.provider_pref).toEqual(['darwin_vm']);
    expect(request.spec.platform?.guest).toEqual({ os: 'darwin', architecture: 'arm64' });
    expect(request.spec.image).toEqual({ kind: 'native_snapshot', reference: receipt.reference });
  });

  it.each(['native', 'wasm', 'emulated'] as const)(
    'preserves an explicit %s mode in guest options',
    async (execution_mode) => {
      const guest = { os: 'darwin', architecture: 'arm64', execution_mode } as const;
      expect((await restore({ guest })).request.spec.platform?.guest).toEqual(guest);
    },
  );

  it.each(['native', 'wasm', 'emulated'] as const)(
    'preserves an explicit %s mode in the platform spec',
    async (execution_mode) => {
      const guest: GuestTarget = { os: 'darwin', architecture: 'arm64', execution_mode };
      const spec = {
        image: { kind: 'registry' as const, reference: { registry: '', repository: 'fixture' } },
        workspace: { empty: {} },
        env: {},
        cpu_seconds: 60,
        memory_mib: 256,
        platform: { guest, git_safe_directories: ['/work'] },
      };
      expect((await restore({ spec })).request.spec.platform).toEqual(spec.platform);
    },
  );
});
