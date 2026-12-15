import { spawnSync } from 'node:child_process';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { describe, expect, it } from 'vitest';

const probeUrl = new URL('../acceptance/darwin-cold.mjs', import.meta.url);
const sdk = `
const observation = globalThis.coldProbeObservation;
const leases = [];
const snapshots = new Map();
let fork;
export class LeaseDeniedError extends Error {
  outcomeUnknown = false;
  variant = 'invalid_spec';
}
export const tenantId = value => value;
export const SandboxWsClient = {
  connect: async () => ({
    limits: async () => ({ active_leases: leases.filter(lease => !lease.released).length,
      max_active_leases: 3, cpu_seconds_used: 0, cpu_seconds_cap: 360,
      max_cpu_seconds_per_request: 120, max_memory_mib_per_request: 512 }),
    listLeases: async () => {
      if (process.env.COLD_PROBE_CLEANUP_FAILURE === 'inventory' && leases.every(lease => lease.released)) {
        const error = new Error('synthetic inventory rejection');
        observation.cleanupErrors.push(error);
        throw error;
      }
      return { leases: leases.map(lease => ({ lease_id: lease.sandboxId, provider: 'darwin_vm',
        image: { kind: 'native_snapshot', reference: { provider: 'darwin_vm', id: 'fork-capture' } },
        state: lease.released ? 'released' : 'running' })) };
    },
    close() {
      observation.events.push('client-close');
      if (process.env.COLD_PROBE_CLEANUP_FAILURE === 'close') {
        const error = new Error('synthetic client close rejection');
        observation.cleanupErrors.push(error);
        throw error;
      }
    },
  }),
};
function lease(id, files = new Map()) {
  const value = { sandboxId: id, provider: 'darwin_vm', released: false, files,
    writeFiles: async entries => { for (const entry of entries) files.set(entry.path, entry.content); },
    snapshot: async () => {
      snapshots.set('capture', new Map(files));
      return { reference: { provider: 'darwin_vm', id: 'capture' } };
    },
    readFile: async ({ path }) => process.env.COLD_PROBE_BODY_FAILURE === 'assertion' && id === 'restored'
      ? 'unexpected restored bytes' : files.get(path),
    delete: async () => { observation.events.push('delete-' + id); value.released = true; },
  };
  leases.push(value);
  return value;
}
export const Sandbox = {
  create: async (_client, options) => {
    observation.created.push(options);
    return lease('parent');
  },
  fromSnapshot: async (_client, capture, options) => {
    observation.restored.push(options);
    const files = snapshots.get(capture.reference.id);
    if (!files) throw new LeaseDeniedError();
    return lease('restored', new Map(files));
  },
  fork: async (_client, { sourceSandbox }) => {
    if (fork) {
      if (process.env.COLD_PROBE_BODY_FAILURE === 'request') {
        observation.bodyError = new Error('synthetic fork retry rejection');
        throw observation.bodyError;
      }
      return fork;
    }
    snapshots.set('fork-capture', new Map(sourceSandbox.files));
    fork = lease('fork', new Map(sourceSandbox.files));
    return fork;
  },
  deleteNativeSnapshot: async (_client, reference) => {
    observation.events.push('delete-' + reference.id);
    if (process.env.COLD_PROBE_CLEANUP_FAILURE === 'snapshots') {
      const error = new Error('synthetic cleanup rejection: ' + reference.id);
      observation.cleanupErrors.push(error);
      throw error;
    }
    return snapshots.delete(reference.id);
  },
};
`;

type Failure = 'none' | 'assertion' | 'request';
type CleanupFailure = 'none' | 'inventory' | 'snapshots' | 'close' | 'receipt';

async function runProbe(
  bodyFailure: Failure,
  cleanupFailure: CleanupFailure,
  executionMode: 'native' | 'wasm' = 'native',
) {
  const root = await mkdtemp(join(tmpdir(), 'cold-probe-'));
  const receiptPath = join(root, 'receipt.json');
  const observationPath = join(root, 'observation.json');
  try {
    if (cleanupFailure === 'receipt') await writeFile(receiptPath, JSON.stringify({ protected: true }));
    await writeFile(
      join(root, 'mount-readiness.json'),
      JSON.stringify({
        schema: 'native-public-mount-readiness-v1',
        harness_pid: process.pid,
        current_leases: 0,
        max_concurrent_leases: 3,
      }),
    );
    const hooks = `
      export async function resolve(specifier, context, next) {
        return specifier === '../dist/index.js' && context.parentURL === ${JSON.stringify(probeUrl.href)}
          ? { url: 'fixture:cold-sdk', shortCircuit: true } : next(specifier, context);
      }
      export async function load(url, context, next) {
        return url === 'fixture:cold-sdk' ? { format: 'module', source: ${JSON.stringify(sdk)}, shortCircuit: true } : next(url, context);
      }`;
    const loader = `import { register } from 'node:module';
      import { writeFileSync } from 'node:fs';
      const observation = globalThis.coldProbeObservation = {
        events: [], cleanupErrors: [], created: [], restored: [],
      };
      process.on('uncaughtExceptionMonitor', error => {
        const leaves = value => value instanceof AggregateError ? value.errors.flatMap(leaves) : [{
          originalBody: value === observation.bodyError,
          originalCleanup: observation.cleanupErrors.includes(value),
          name: value?.name, message: value?.message, code: value?.code,
        }];
        observation.error = { originalBody: error === observation.bodyError,
          originalCleanup: observation.cleanupErrors.includes(error), aggregate: error instanceof AggregateError,
          leaves: leaves(error) };
      });
      process.on('exit', () => writeFileSync(${JSON.stringify(observationPath)}, JSON.stringify(observation)));
      register(${JSON.stringify(`data:text/javascript;base64,${Buffer.from(hooks).toString('base64')}`)}, import.meta.url);`;
    const result = spawnSync(
      process.env.JS_BINARY__NODE_BINARY ?? process.execPath,
      ['--import', `data:text/javascript;base64,${Buffer.from(loader).toString('base64')}`, fileURLToPath(probeUrl)],
      {
        encoding: 'utf8',
        timeout: 10_000,
        env: {
          SANDBOX_DARWIN_COLD_SNAPSHOTS: 'true',
          SANDBOX_DARWIN_MODE: executionMode,
          SANDBOX_DARWIN_STARTUP_SECONDS: '1',
          SANDBOX_TENANT: 'cold-test',
          SANDBOX_DARWIN_IMAGE: '{}',
          TROGON_SANDBOX_TEST_COLD_RECEIPT: receiptPath,
          TROGON_SANDBOX_TEST_CUSTODY_ROOT: root,
          COLD_PROBE_BODY_FAILURE: bodyFailure,
          COLD_PROBE_CLEANUP_FAILURE: cleanupFailure,
        },
      },
    );
    if (result.error) throw result.error;
    const receipt = JSON.parse(
      await readFile(receiptPath, 'utf8').catch((error: NodeJS.ErrnoException) => {
        if (error.code === 'ENOENT') return 'null';
        throw error;
      }),
    );
    const observation = JSON.parse(
      await readFile(observationPath, 'utf8').catch((error) => {
        throw new Error(`Could not observe the public probe (exit ${result.status}): ${result.stderr}`, {
          cause: error,
        });
      }),
    );
    if (!receipt) throw new Error(`The public probe did not write a receipt: ${result.stderr}`);
    return { ...result, receipt, observation };
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}

describe('public cold probe failure reporting', () => {
  it('targets Wasm for cold capture and restore when the managed worker selects it', async () => {
    const result = await runProbe('none', 'none', 'wasm');
    expect(result.status).toBe(0);
    expect(result.receipt.status).toBe('passed');
    expect(result.observation.created[0].guest).toEqual({
      os: 'darwin',
      architecture: 'arm64',
      execution_mode: 'wasm',
    });
    expect(result.observation.restored[0].guest).toEqual({
      os: 'darwin',
      architecture: 'arm64',
      execution_mode: 'wasm',
    });
  });

  it('records a failed body assertion when cleanup succeeds', async () => {
    const result = await runProbe('assertion', 'none');
    expect(result.status).toBe(1);
    expect(result.stderr).toContain('AssertionError');
    expect(result.receipt.cleanup).toEqual({ leasesReleased: true, captureDeleted: true, inventoryReleased: true });
    expect(result.receipt.status).toBe('failed');
  });

  it('preserves a body assertion together with a cleanup rejection', async () => {
    const result = await runProbe('assertion', 'snapshots');
    expect(result.status).toBe(1);
    expect(result.receipt.status).toBe('failed');
    expect(result.stderr).toContain('synthetic cleanup rejection: capture');
    expect(result.stderr).toContain('AssertionError');
    expect(result.stderr).toContain('unexpected restored bytes');
  });

  it('retains the exact body error when cleanup succeeds', async () => {
    const result = await runProbe('request', 'none');
    expect(result.status).toBe(1);
    expect(result.observation.error.originalBody).toBe(true);
    expect(result.observation.error.aggregate).toBe(false);
    expect(result.receipt.status).toBe('failed');
  });

  it('retains the body error and every capture cleanup error after attempting all owned cleanup', async () => {
    const result = await runProbe('request', 'snapshots');
    expect(result.status).toBe(1);
    expect(result.receipt.status).toBe('failed');
    expect(result.observation.events).toEqual([
      'delete-parent',
      'delete-restored',
      'delete-fork',
      'delete-capture',
      'delete-fork-capture',
      'client-close',
    ]);
    expect(result.observation.error.aggregate).toBe(true);
    expect(result.observation.error.leaves).toEqual([
      { originalBody: true, originalCleanup: false, name: 'Error', message: 'synthetic fork retry rejection' },
      { originalBody: false, originalCleanup: true, name: 'Error', message: 'synthetic cleanup rejection: capture' },
      {
        originalBody: false,
        originalCleanup: true,
        name: 'Error',
        message: 'synthetic cleanup rejection: fork-capture',
      },
    ]);
  });

  it('records and retains a cleanup-only error after a successful body', async () => {
    const result = await runProbe('none', 'inventory');
    expect(result.status).toBe(1);
    expect(result.receipt.checks.forkCaptureDeletedChildSurvives).toBe(true);
    expect(result.receipt.status).toBe('failed');
    expect(result.observation.error.originalCleanup).toBe(true);
    expect(result.observation.error.aggregate).toBe(false);
  });

  it('preserves a body error and still writes the failed receipt when client close fails', async () => {
    const result = await runProbe('request', 'close');
    expect(result.status).toBe(1);
    expect(
      result.observation.error.leaves.map((error: { originalBody: boolean; originalCleanup: boolean }) => [
        error.originalBody,
        error.originalCleanup,
      ]),
    ).toEqual([
      [true, false],
      [false, true],
    ]);
    expect(result.receipt.status).toBe('failed');
  });

  it('preserves a body error alongside receipt publication failure without clobbering the old receipt', async () => {
    const result = await runProbe('request', 'receipt');
    expect(result.status).toBe(1);
    expect(result.receipt).toEqual({ protected: true });
    expect(result.observation.error.aggregate).toBe(true);
    expect(result.observation.error.leaves[0].originalBody).toBe(true);
    expect(result.observation.error.leaves[1].code).toBe('EEXIST');
  });

  it('keeps the successful receipt and completion output', async () => {
    const result = await runProbe('none', 'none');
    expect(result.status).toBe(0);
    expect(result.receipt.status).toBe('passed');
    expect(Object.values(result.receipt.checks).every((value) => value === true)).toBe(true);
    expect(result.receipt.limits.afterCleanup.active_leases).toBe(0);
    expect(result.observation.events.at(-1)).toBe('client-close');
    expect(result.stdout).toContain('lease cleanup passed.');
  });
});
