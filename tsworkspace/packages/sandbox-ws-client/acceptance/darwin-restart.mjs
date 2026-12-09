import assert from 'node:assert/strict';
import { setTimeout as delay } from 'node:timers/promises';

import { Sandbox, SandboxWsClient, tenantId } from '../dist/index.js';
import { requestWorkerRestart } from './darwin-lifecycle.mjs';
import { darwinGuest } from './darwin-target.mjs';

const env = process.env;
const custodyRoot = env.TROGON_SANDBOX_TEST_CUSTODY_ROOT;
assert.ok(custodyRoot, 'worker restart acceptance requires TROGON_SANDBOX_TEST_CUSTODY_ROOT');

const client = await SandboxWsClient.connect({
  gatewayHttpUrl: env.SANDBOX_GATEWAY_HTTP_URL,
  gatewayWsUrl: env.SANDBOX_GATEWAY_WS_URL,
  apiKey: env.SANDBOX_API_KEY,
});
let lease;
let released = false;
try {
  const baseline = (await client.limits()).active_leases;
  lease = await Sandbox.create(client, {
    tenant: tenantId(env.SANDBOX_TENANT),
    guest: darwinGuest(env),
    spec: {
      image: { kind: 'registry', reference: JSON.parse(env.SANDBOX_DARWIN_IMAGE) },
      workspace: { empty: {} },
      working_dir: '/tmp',
      env: {},
      memory_mib: 512,
      cpu_seconds: 60,
    },
    networkPolicy: 'deny-all',
    timeoutMs: (Number(env.SANDBOX_DARWIN_STARTUP_SECONDS) + 300) * 1000,
  });
  const response = await requestWorkerRestart(custodyRoot, lease.sandboxId);
  assert.equal(response.status, 'restarted');
  assert.equal(response.lease_id, lease.sandboxId);
  assert.equal(response.old_host_absent, true);
  assert.equal(response.fresh_worker_current_leases, 0);
  assert.notEqual(response.old_worker_pid, response.replacement_worker_pid);

  const deadline = Date.now() + 120_000;
  do {
    const state = (await client.listLeases()).leases.find((row) => row.lease_id === lease.sandboxId)?.state;
    if ((state === 'released' || state === undefined) && (await client.limits()).active_leases === baseline) {
      released = true;
      break;
    }
    await delay(1000);
  } while (Date.now() < deadline);
  assert.ok(released, 'the broker must settle the restarted worker lease and return tenant quota');
  console.log('Public worker restart passed host retirement, replacement heartbeat and lease settlement.');
} finally {
  try {
    if (lease && !released) await client.deleteLease(lease.sandboxId);
  } finally {
    client.close();
  }
}
