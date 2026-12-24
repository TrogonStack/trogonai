import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFile, writeFile } from 'node:fs/promises';

import { LeaseDeniedError, Sandbox, SandboxWsClient, tenantId } from '../dist/index.js';
import { darwinGuest } from './darwin-target.mjs';

const env = process.env;
for (const name of ['TROGON_SANDBOX_TEST_SPICEDB_ENDPOINT', 'TROGON_SANDBOX_TEST_SPICEDB_TOKEN'])
  assert.equal(env[name] === undefined, true, 'privileged fixture environment must be absent');
assert.equal(env.SANDBOX_DARWIN_COLD_SNAPSHOTS, 'true');
assert.ok(env.TROGON_SANDBOX_TEST_COLD_RECEIPT);
const receipt = {
  schema: 'native-public-cold-v1',
  harness_pid: process.ppid,
  status: 'starting',
  checks: {},
  leaseIds: [],
  cleanup: {},
};
const client = await SandboxWsClient.connect({
  gatewayHttpUrl: env.SANDBOX_GATEWAY_HTTP_URL,
  gatewayWsUrl: env.SANDBOX_GATEWAY_WS_URL,
  apiKey: env.SANDBOX_API_KEY,
});
const timeoutMs = (Number(env.SANDBOX_DARWIN_STARTUP_SECONDS) + 60) * 1000;
const tenant = tenantId(env.SANDBOX_TENANT);
const boundedRestore = () => ({
  tenant,
  guest: darwinGuest(env),
  networkPolicy: 'deny-all',
  timeoutMs,
  spec: {
    image: { kind: 'registry', reference: JSON.parse(env.SANDBOX_DARWIN_IMAGE) },
    workspace: { empty: {} },
    working_dir: '/tmp',
    env: {},
    cpu_seconds: 120,
    memory_mib: 512,
  },
});
async function captureLimits(stage) {
  const limits = await client.limits();
  const value = {
    active_leases: limits.active_leases,
    max_active_leases: limits.max_active_leases,
    cpu_seconds_used: limits.cpu_seconds_used,
    cpu_seconds_cap: limits.cpu_seconds_cap,
    max_cpu_seconds_per_request: limits.max_cpu_seconds_per_request,
    max_memory_mib_per_request: limits.max_memory_mib_per_request,
  };
  for (const field of Object.values(value)) assert.ok(Number.isSafeInteger(field) && field >= 0);
  receipt.limits ??= {};
  receipt.limits[stage] = value;
  return value;
}

const marker = '/tmp/sdk-cold-' + randomUUID();
const owned = [];
let capture;
let captureDeleted = false;
let forkCapture;
let forkCaptureDeleted = false;
const errors = [];
try {
  const readiness = JSON.parse(await readFile(env.TROGON_SANDBOX_TEST_CUSTODY_ROOT + '/mount-readiness.json', 'utf8'));
  assert.equal(readiness.schema, 'native-public-mount-readiness-v1');
  assert.equal(readiness.harness_pid, process.ppid);
  assert.equal(readiness.current_leases, 0);
  assert.equal(readiness.max_concurrent_leases, 3);
  receipt.checks.workerCapacityThree = true;
  const baseline = await captureLimits('before');
  assert.equal(baseline.active_leases, 0);
  assert.ok(baseline.max_active_leases >= 3 && baseline.cpu_seconds_cap - baseline.cpu_seconds_used >= 360);
  assert.ok(baseline.max_cpu_seconds_per_request >= 120 && baseline.max_memory_mib_per_request >= 512);

  const parent = await Sandbox.create(client, {
    tenant,
    providerPref: ['darwin_vm'],
    guest: darwinGuest(env),
    spec: {
      image: { kind: 'registry', reference: JSON.parse(env.SANDBOX_DARWIN_IMAGE) },
      workspace: { empty: {} },
      working_dir: '/tmp',
      env: {},
      cpu_seconds: 120,
      memory_mib: 512,
    },
    networkPolicy: 'deny-all',
    timeoutMs,
  });
  owned.push(parent);
  receipt.leaseIds.push(parent.sandboxId);
  await captureLimits('parent');
  await parent.writeFiles([{ path: marker, content: 'captured\n' }]);
  capture = await parent.snapshot({ acceptNative: true });
  assert.ok('reference' in capture);
  assert.equal(capture.reference.provider, 'darwin_vm');
  receipt.checks.nativeCapture = true;
  await parent.writeFiles([{ path: marker, content: 'parent\n' }]);
  const restored = await Sandbox.fromSnapshot(client, capture, boundedRestore());
  owned.push(restored);
  receipt.leaseIds.push(restored.sandboxId);
  await captureLimits('restored');
  assert.equal(await restored.readFile({ path: marker }), 'captured\n');
  await restored.writeFiles([{ path: marker, content: 'restored\n' }]);
  assert.equal(await parent.readFile({ path: marker }), 'parent\n');
  receipt.checks.snapshotRestoreIndependent = true;
  const key = randomUUID();
  const fork = await Sandbox.fork(client, { sourceSandbox: parent, idempotencyKey: key, timeoutMs });
  owned.push(fork);
  receipt.leaseIds.push(fork.sandboxId);
  await captureLimits('fork');
  assert.equal(fork.provider, 'darwin_vm');
  const forkRow = (await client.listLeases()).leases.find((row) => row.lease_id === fork.sandboxId);
  assert.ok(forkRow);
  assert.equal(forkRow.provider, 'darwin_vm');
  assert.equal(forkRow.image.kind, 'native_snapshot');
  forkCapture = forkRow.image.reference;
  assert.equal(forkCapture.provider, 'darwin_vm');
  assert.notDeepEqual(forkCapture, capture.reference);
  receipt.checks.forkCaptureBoundToOwnedLease = true;
  assert.equal(await fork.readFile({ path: marker }), 'parent\n');
  await fork.writeFiles([{ path: marker, content: 'fork\n' }]);
  assert.equal(await parent.readFile({ path: marker }), 'parent\n');
  assert.equal(await restored.readFile({ path: marker }), 'restored\n');
  const retry = await Sandbox.fork(client, { sourceSandbox: parent, idempotencyKey: key, timeoutMs });
  assert.equal(retry.sandboxId, fork.sandboxId);
  await captureLimits('forkRetry');
  receipt.checks.publicForkIndependentAndIdempotent = true;
  assert.equal(await Sandbox.deleteNativeSnapshot(client, capture.reference), true);
  captureDeleted = true;
  assert.equal(await Sandbox.deleteNativeSnapshot(client, capture.reference), false);
  const refusal = await Sandbox.fromSnapshot(client, capture, boundedRestore()).then(
    async (unexpected) => {
      owned.push(unexpected);
      return null;
    },
    (error) => error,
  );
  assert.ok(refusal instanceof LeaseDeniedError);
  assert.equal(refusal.outcomeUnknown, false);
  assert.equal(refusal.variant, 'invalid_spec');
  await captureLimits('deletedReferenceRefusal');
  receipt.checks.deletedReferenceRefused = true;
  assert.equal(await restored.readFile({ path: marker }), 'restored\n');
  assert.equal(await fork.readFile({ path: marker }), 'fork\n');
  receipt.checks.childrenSurviveCaptureDeletion = true;
  assert.equal(await Sandbox.deleteNativeSnapshot(client, forkCapture), true);
  forkCaptureDeleted = true;
  assert.equal(await Sandbox.deleteNativeSnapshot(client, forkCapture), false);
  assert.equal(await fork.readFile({ path: marker }), 'fork\n');
  receipt.checks.forkCaptureDeletedChildSurvives = true;
  receipt.status = 'passed';
} catch (error) {
  receipt.status = 'failed';
  errors.push(error);
}
try {
  const results = await Promise.allSettled(owned.map((sandbox) => sandbox.delete()));
  receipt.cleanup.leasesReleased = results.every((result) => result.status === 'fulfilled');
  const captures = [
    ...(capture && !captureDeleted ? [{ reference: capture.reference, field: 'captureDeleted' }] : []),
    ...(forkCapture && !forkCaptureDeleted ? [{ reference: forkCapture, field: 'forkCaptureDeleted' }] : []),
  ];
  const deleted = await Promise.allSettled(
    captures.map(async ({ reference, field }) => {
      await Sandbox.deleteNativeSnapshot(client, reference);
      receipt.cleanup[field] = true;
    }),
  );
  const failures = deleted.filter((result) => result.status === 'rejected').map((result) => result.reason);
  if (failures.length) throw new AggregateError(failures, 'Owned snapshot cleanup failed');
  const inventory = await client.listLeases();
  receipt.cleanup.inventoryReleased = receipt.leaseIds.every(
    (id) => inventory.leases.find((lease) => lease.lease_id === id)?.state === 'released',
  );
  assert.equal(receipt.cleanup.leasesReleased, true);
  assert.equal(receipt.cleanup.inventoryReleased, true);
  assert.equal((await captureLimits('afterCleanup')).active_leases, 0);
} catch (error) {
  receipt.status = 'failed';
  errors.push(error);
}
try {
  client.close();
} catch (error) {
  receipt.status = 'failed';
  errors.push(error);
}
try {
  await writeFile(env.TROGON_SANDBOX_TEST_COLD_RECEIPT, JSON.stringify(receipt, null, 2) + '\n', {
    flag: 'wx',
    mode: 0o600,
  });
} catch (error) {
  errors.push(error);
}
if (errors.length === 1) throw errors[0];
if (errors.length > 1) throw new AggregateError(errors, 'Cold probe and cleanup failed');
console.log(
  `Public Darwin ${darwinGuest(env).execution_mode} cold snapshot, restore, fork, independent writes, deletion and lease cleanup passed.`,
);
