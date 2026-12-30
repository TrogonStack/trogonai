import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, rm, symlink } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const script = fileURLToPath(new URL("./worker-preflight.mjs", import.meta.url));

async function inspect(env) {
  const child = spawn(process.execPath, [script], { env });
  let output = "";
  child.stdout.on("data", chunk => { output += chunk; });
  const [code] = await once(child, "close");
  const result = JSON.parse(output);
  assert.equal(code, result.ready ? 0 : 1);
  assert.equal(output.includes("private-test-value"), false);
  return result;
}

test("an incomplete launch or an external destination fails closed", async () => {
  for (const registry of [undefined, "{", JSON.stringify({ proxy: {
    protocol: "openai-chat-completions", base_url: "http://127.0.0.1:8080@external/v1",
    auth: { type: "bearer", env: "TROGONAI_HOSTED_PROXY_KEY" }, model_metadata: { test: {} },
  } })]) {
    const result = await inspect({ TROGONAI_HOSTED_PROVIDER: registry });
    assert.equal(result.ready, false);
    assert.equal(result.checks.loopback_route, false);
    assert.equal(result.checks.listener, false);
  }
});

test("a loopback listener is tested without sending HTTP or the key", async t => {
  const directory = await mkdtemp(join(tmpdir(), "preflight-"));
  t.after(() => rm(directory, { recursive: true, force: true }));
  await symlink(process.execPath, join(directory, "trogonai-agent"));
  let received = 0;
  const server = createServer(socket => socket.on("data", data => { received += data.length; }));
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => server.close());
  const result = await inspect({
    PATH: directory,
    TROGONAI_HOSTED_PROXY_KEY: "private-test-value",
    TROGONAI_HOSTED_PROVIDER: JSON.stringify({ proxy: {
      protocol: "openai-chat-completions", base_url: "http://127.0.0.1:" + server.address().port + "/v1",
      auth: { type: "bearer", env: "TROGONAI_HOSTED_PROXY_KEY" }, model_metadata: { test: {} },
    } }),
  });
  assert.equal(result.checks.listener, true);
  assert.equal(result.checks.agent, true);
  assert.match(result.agent_sha256, /^[0-9a-f]{64}$/);
  assert.equal(received, 0);
});
