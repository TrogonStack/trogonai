import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { once } from "node:events";
import { mkdtemp, readFile, rm, symlink, writeFile } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const script = fileURLToPath(new URL("./worker-preflight.mjs", import.meta.url));
const linuxWorker = fileURLToPath(new URL("./linux-worker", import.meta.url));

async function sha256(path) {
  return createHash("sha256").update(await readFile(path)).digest("hex");
}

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
  const cases = [
    { registry: undefined, reason: "missing" },
    { registry: "{", reason: "invalid_json" },
    {
      registry: JSON.stringify({ proxy: {
        protocol: "openai-chat-completions", base_url: "http://127.0.0.1:8080/v1",
        auth: { type: "bearer", env: "TROGONAI_HOSTED_PROXY_KEY" }, model_metadata: null,
      } }),
      reason: "invalid_shape",
    },
    {
      registry: JSON.stringify({ proxy: {
        protocol: "openai-chat-completions",
        base_url: "http://127.0.0.1:8080@external/v1",
        auth: { type: "bearer", env: "TROGONAI_HOSTED_PROXY_KEY" },
        model_metadata: { test: {} },
      } }),
      reason: "non_loopback",
    },
  ];
  for (const { registry, reason } of cases) {
    const result = await inspect({ TROGONAI_HOSTED_PROVIDER: registry });
    assert.equal(result.ready, false);
    assert.equal(result.checks.loopback_route, false);
    assert.equal(result.checks.listener, false);
    assert.equal(result.configuration_reason, reason);
    assert.ok(result.failures.includes(`configuration_${reason}`));
  }
});

test("a valid route with no listener reports local proxy reachability", async () => {
  const result = await inspect({
    TROGONAI_HOSTED_PROVIDER: JSON.stringify({ proxy: {
      protocol: "openai-chat-completions", base_url: "http://127.0.0.1:1/v1",
      auth: { type: "bearer", env: "TROGONAI_HOSTED_PROXY_KEY" },
      model_metadata: { test: {} },
    } }),
    TROGONAI_HOSTED_PROXY_KEY: "private-test-value",
  });
  assert.equal(result.configuration_reason, "valid");
  assert.equal(result.checks.listener, false);
  assert.ok(result.failures.includes("local_proxy_unreachable"));
});

test("a loopback listener and expected agent digest pass without HTTP or the key", async t => {
  const directory = await mkdtemp(join(tmpdir(), "preflight-"));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const agent = join(directory, "trogonai-agent");
  await symlink(process.execPath, agent);
  let received = 0;
  const server = createServer(socket => socket.on("data", data => { received += data.length; }));
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => server.close());
  const result = await inspect({
    PATH: directory,
    TROGONAI_HOSTED_EXPECTED_AGENT_SHA256: await sha256(agent),
    TROGONAI_HOSTED_PROXY_KEY: "private-test-value",
    TROGONAI_HOSTED_PROVIDER: JSON.stringify({ proxy: {
      protocol: "openai-chat-completions", base_url: "http://127.0.0.1:" + server.address().port + "/v1",
      auth: { type: "bearer", env: "TROGONAI_HOSTED_PROXY_KEY" }, model_metadata: { test: {} },
    } }),
  });
  assert.equal(result.checks.listener, true);
  assert.equal(result.checks.agent, true);
  assert.equal(result.checks.agent_digest_matches, true);
  assert.match(result.agent_sha256, /^[0-9a-f]{64}$/);
  assert.equal(result.egress_verification, "not_requested");
  assert.equal(result.checks.egress_denied, null);
  assert.equal(received, 0);
});

test("preflight rejects an ignored digest, invalid egress selection and a blank proxy key", async () => {
  const result = await inspect({
    TROGONAI_HOSTED_COMPONENT: "embedded",
    TROGONAI_HOSTED_EXPECTED_COMPONENT_SHA256: "0".repeat(64),
    TROGONAI_HOSTED_VERIFY_EGRESS: "yes",
    TROGONAI_HOSTED_PROXY_KEY: " ",
  });
  assert.equal(result.checks.component_digest_matches, false);
  assert.ok(result.failures.includes("component_not_selected"));
  assert.ok(result.failures.includes("egress_selection_invalid"));
  assert.ok(result.failures.includes("proxy_key_missing"));
});

test("agent and component digest mismatches fail closed", async t => {
  const directory = await mkdtemp(join(tmpdir(), "preflight-"));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const agent = join(directory, "trogonai-agent");
  const component = join(directory, "hosted.wasm");
  await symlink(process.execPath, agent);
  await writeFile(component, "component");
  const provider = JSON.stringify({ proxy: {
    protocol: "openai-chat-completions", base_url: "http://127.0.0.1:1/v1",
    auth: { type: "bearer", env: "TROGONAI_HOSTED_PROXY_KEY" },
    model_metadata: { test: {} },
  } });
  const base = {
    PATH: directory,
    TROGONAI_HOSTED_COMPONENT: component,
    TROGONAI_HOSTED_PROVIDER: provider,
    TROGONAI_HOSTED_PROXY_KEY: "private-test-value",
  };
  const wrongAgent = await inspect({ ...base, TROGONAI_HOSTED_EXPECTED_AGENT_SHA256: "0".repeat(64) });
  assert.equal(wrongAgent.checks.agent_digest_matches, false);
  assert.ok(wrongAgent.failures.includes("agent_digest_mismatch"));
  const wrongComponent = await inspect({
    ...base,
    TROGONAI_HOSTED_EXPECTED_AGENT_SHA256: await sha256(agent),
    TROGONAI_HOSTED_EXPECTED_COMPONENT_SHA256: "0".repeat(64),
  });
  assert.equal(wrongComponent.checks.component_digest_matches, false);
  assert.ok(wrongComponent.failures.includes("component_digest_mismatch"));
});

test("the Linux worker preflight proves isolated loopback and denied egress", { skip: process.env.TROGONAI_HOSTED_DOCKER_TEST === "0" }, async t => {
  const image = "node:26-slim";
  const inspection = spawnSync("docker", ["image", "inspect", "--format", "{{.Architecture}}", image],
    { encoding: "utf8", timeout: 10000 });
  if (inspection.status !== 0 && process.env.TROGONAI_HOSTED_DOCKER_TEST !== "1") {
    return t.skip("needs Docker and a local node:26-slim image");
  }
  assert.equal(inspection.status, 0, "Docker and a local node:26-slim image are required");
  const architecture = inspection.stdout.trim();
  const directory = await mkdtemp(join(tmpdir(), "linux-worker-"));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const agent = join(directory, "trogonai-agent");
  const component = join(directory, "hosted.wasm");
  await writeFile(agent, "agent", { mode: 0o755 });
  await writeFile(component, "component");
  const env = { ...process.env, WORKER_IMAGE: image, WORKER_PLATFORM: `linux/${architecture}` };
  delete env.TROGONAI_HOSTED_EXPECTED_AGENT_SHA256;
  delete env.TROGONAI_HOSTED_EXPECTED_COMPONENT_SHA256;
  const run = () => spawnSync(linuxWorker, [agent, component, "--preflight"],
    { env, encoding: "utf8", timeout: 30000 });
  const { stdout, stderr, status } = run();
  assert.equal(status, 0);
  const result = JSON.parse(stdout);
  assert.equal(result.ready, true);
  assert.equal(result.configuration_reason, "valid");
  assert.equal(result.checks.configuration, true);
  assert.equal(result.checks.listener, true);
  assert.equal(result.checks.agent_digest_matches, true);
  assert.equal(result.checks.component_digest_matches, true);
  assert.equal(result.checks.egress_denied, true);
  assert.equal(result.egress_verification, "ENETUNREACH");
  assert.equal(stdout.includes("preflight-test"), false);
  assert.equal(stderr.includes("preflight listener received bytes"), false);

  env.TROGONAI_HOSTED_EXPECTED_AGENT_SHA256 = "0".repeat(64);
  env.TROGONAI_HOSTED_EXPECTED_COMPONENT_SHA256 = "1".repeat(64);
  const mismatch = run();
  assert.equal(mismatch.status, 1);
  assert.deepEqual(JSON.parse(mismatch.stdout).failures, ["agent_digest_mismatch", "component_digest_mismatch"]);
});
