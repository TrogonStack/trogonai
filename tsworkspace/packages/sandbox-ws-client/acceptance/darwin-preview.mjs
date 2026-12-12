import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { setTimeout as delay } from 'node:timers/promises';

import { Sandbox, SandboxWsClient, tenantId } from '../dist/index.js';
import { darwinGuest } from './darwin-target.mjs';

const env = process.env;
const port = 18080;
const listener = await readFile(env.TROGON_DARWIN_NETWORK_LISTENER);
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
    timeoutMs: (Number(env.SANDBOX_DARWIN_STARTUP_SECONDS) + 120) * 1000,
  });
  let liveUrl;
  try {
    const path = '/tmp/application-' + randomUUID();
    const expected = 'preview-' + randomUUID();
    await sandbox.writeFiles([{ path, content: listener, mode: 0o700 }]);
    await sandbox.runCommand({ cmd: path, args: ['127.0.0.1', String(port), expected], detached: true });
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
