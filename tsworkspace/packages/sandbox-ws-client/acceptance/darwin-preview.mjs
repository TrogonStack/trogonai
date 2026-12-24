import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';

import { Sandbox, SandboxWsClient, tenantId } from '../dist/index.js';
import { darwinGuest } from './darwin-target.mjs';

const env = process.env;
const port = 18080;
const leaseSeconds = Number(env.SANDBOX_DARWIN_STARTUP_SECONDS) + 120;
const listener = await readFile(env.TROGON_DARWIN_NETWORK_LISTENER);

async function checkCliPreview(id, expected) {
  const entry = fileURLToPath(new URL('./darwin-worker.mjs', import.meta.url));
  const { stdout } = await promisify(execFile)(process.execPath, [entry, 'cli', 'domain', id, String(port), '--json'], {
    timeout: 30_000,
  });
  const endpoint = JSON.parse(stdout);
  assert.equal(endpoint.outcome, 'preview_only');
  const response = await fetch(endpoint.url, { redirect: 'error' });
  if (response.status !== 200) {
    const reason = (await response.text()).match(
      /invalid_preview_response|upstream_not_ready|upstream_resolution_failed|upstream_unreachable/,
    );
    throw new Error('CLI preview HTTP ' + response.status + ' ' + (reason?.[0] ?? 'unexpected response'));
  }
  assert.equal(await response.text(), expected);
}

const client = await SandboxWsClient.connect({
  gatewayHttpUrl: env.SANDBOX_GATEWAY_HTTP_URL,
  gatewayWsUrl: env.SANDBOX_GATEWAY_WS_URL,
  apiKey: env.SANDBOX_API_KEY,
});
try {
  const sandbox = await Sandbox.create(client, {
    tenant: tenantId(env.SANDBOX_TENANT),
    guest: darwinGuest(env),
    spec: {
      image: { kind: 'registry', reference: JSON.parse(env.SANDBOX_DARWIN_IMAGE) },
      workspace: { empty: {} },
      working_dir: '/tmp',
      env: {},
      exposed_ports: [port],
      memory_mib: 512,
      cpu_seconds: 60,
    },
    networkPolicy: 'deny-all',
    timeoutMs: leaseSeconds * 1000,
  });
  let liveUrl;
  try {
    const path = '/tmp/application-' + randomUUID();
    const expected = 'preview-' + randomUUID();
    await sandbox.writeFiles([{ path, content: listener, mode: 0o700 }]);
    // Wasm advances the guest clock between interrupts. Keep the listener alive across
    // wall-clock URL expiry, with the same lifetime bound as the enclosing lease.
    const server = await sandbox.runCommand({
      cmd: path,
      args: ['127.0.0.1', String(port), expected],
      detached: true,
      ...(darwinGuest(env).execution_mode === 'wasm' ? { timeoutSeconds: leaseSeconds } : {}),
    });
    const preview = await sandbox.preview(port, { waitMs: 15_000 });
    await assert.rejects(() => sandbox.domain(port), /available through sandbox\.preview\(\) only/);
    const response = await fetch(preview.url, { redirect: 'error' });
    assert.equal(response.status, 200);
    assert.equal(await response.text(), expected);
    await assert.rejects(() => sandbox.preview(port + 1));
    assert.equal((await fetch(preview.url.replace('/18080/', '/18081/'))).status, 401);
    assert.equal((await fetch(new URL('_sandbox/v1/status', preview.url))).status, 403);
    await delay(Math.max(0, preview.expiresAt.getTime() - Date.now()) + 1100);
    assert.equal((await fetch(preview.url)).status, 401);
    if (darwinGuest(env).execution_mode === 'wasm') {
      const state = await client.pollCommand(sandbox.sandboxId, server.cmdId);
      if (state.outcome === 'completed') throw new Error(state.timed_out ? 'listener timed out' : 'listener exited');
      assert.equal(state.outcome, 'running');
      console.log('Guest listener still running');
      await checkCliPreview(sandbox.sandboxId, expected);
    }
    liveUrl = (await sandbox.preview(port)).url;
  } finally {
    await sandbox.delete();
  }
  assert.equal((await fetch(liveUrl)).status, 403);
  console.log(
    'Public guest preview passed exact bytes, bare endpoint refusal, port scope, reserved paths, expiry and lease release.',
  );
} finally {
  client.close();
}
