import assert from 'node:assert/strict';
import { setTimeout as delay } from 'node:timers/promises';

import { Sandbox, SandboxWsClient, tenantId } from '../dist/index.js';
import { darwinGuest } from './darwin-target.mjs';

const env = process.env;
const connect = () =>
  SandboxWsClient.connect({
    gatewayHttpUrl: env.SANDBOX_GATEWAY_HTTP_URL,
    gatewayWsUrl: env.SANDBOX_GATEWAY_WS_URL,
    apiKey: env.SANDBOX_API_KEY,
  });

const owner = await connect();
const observer = await connect();
let lease;
let released = false;
try {
  const baseline = (await observer.limits()).active_leases;
  lease = await Sandbox.create(owner, {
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
    idleTimeoutMs: 20_000,
    timeoutMs: (Number(env.SANDBOX_DARWIN_STARTUP_SECONDS) + 300) * 1000,
  });
  const leaseState = async () =>
    (await observer.listLeases()).leases.find((row) => row.lease_id === lease.sandboxId)?.state;
  owner.close();
  assert.equal(await leaseState(), 'running', 'the independent observer must see the running lease after disconnect');
  assert.equal((await observer.limits()).active_leases, baseline + 1);
  const deadline = Date.now() + 120_000;
  do {
    const state = await leaseState();
    if ((state === 'released' || state === undefined) && (await observer.limits()).active_leases === baseline) {
      released = true;
      break;
    }
    await delay(1000);
  } while (Date.now() < deadline);
  assert.ok(released, 'the broker must release the idle lease and return the tenant quota');
  console.log('Public guest disconnect passed independent observation, idle release and tenant quota recovery.');
} finally {
  try {
    if (lease && !released) await observer.deleteLease(lease.sandboxId);
  } finally {
    owner.close();
    observer.close();
  }
}
