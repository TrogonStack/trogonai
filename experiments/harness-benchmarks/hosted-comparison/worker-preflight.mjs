// Run inside the worker container. Never print the registry, its key or proxy responses.
import { constants, createReadStream } from "node:fs";
import { access, stat } from "node:fs/promises";
import { createHash } from "node:crypto";
import { isAbsolute, join } from "node:path";
import { createConnection } from "node:net";

const digestPattern = /^[0-9a-f]{64}$/;
const egressDestination = { host: "192.0.2.1", port: 443 };

async function available(path, mode) {
  try {
    await access(path, mode);
    return (await stat(path)).isFile();
  } catch {
    return false;
  }
}

async function fileDigest(path) {
  try {
    if (!(await stat(path)).isFile()) return null;
    const hash = createHash("sha256");
    for await (const chunk of createReadStream(path)) hash.update(chunk);
    return hash.digest("hex");
  } catch {
    return null;
  }
}

async function agentDigest() {
  for (const directory of (process.env.PATH || "").split(":")) {
    if (!isAbsolute(directory)) continue;
    const path = join(directory, "trogonai-agent");
    if (await available(path, constants.X_OK)) return fileDigest(path);
  }
  return null;
}

function parseRoute() {
  const raw = process.env.TROGONAI_HOSTED_PROVIDER;
  if (raw === undefined) return { ok: false, reason: "missing" };
  let registry;
  try {
    registry = JSON.parse(raw);
  } catch {
    return { ok: false, reason: "invalid_json" };
  }
  if (!registry || typeof registry !== "object" || Array.isArray(registry)) {
    return { ok: false, reason: "invalid_shape" };
  }
  const providers = Object.values(registry);
  if (providers.length !== 1) return { ok: false, reason: "invalid_shape" };
  const route = providers[0];
  const validRoute = route && typeof route === "object" && !Array.isArray(route) &&
    typeof route.base_url === "string" &&
    ["bearer", "x-api-key"].includes(route.auth?.type) &&
    route.auth?.env === "TROGONAI_HOSTED_PROXY_KEY" &&
    route.model_metadata !== null && typeof route.model_metadata === "object" && !Array.isArray(route.model_metadata) &&
    Object.keys(route.model_metadata).length === 1 &&
    ["openai-chat-completions", "openai-responses", "anthropic-messages"].includes(route.protocol);
  if (!validRoute) return { ok: false, reason: "invalid_shape" };
  const match = /^http:\/\/127\.0\.0\.1:([1-9][0-9]{0,4})\/v1$/.exec(route.base_url);
  if (!match || Number(match[1]) > 65535) return { ok: false, reason: "non_loopback" };
  return { ok: true, port: Number(match[1]) };
}

function expectedDigest(name) {
  const value = process.env[name];
  if (value === undefined) return { present: false, valid: false, value: null };
  if (!digestPattern.test(value)) return { present: true, valid: false, value: null };
  return { present: true, valid: true, value };
}

function accepting(port) {
  return new Promise(resolve => {
    const socket = createConnection({ host: "127.0.0.1", port });
    const finish = ok => { socket.destroy(); resolve(ok); };
    socket.once("connect", () => finish(true));
    socket.once("error", () => finish(false));
    socket.setTimeout(1500, () => finish(false));
  });
}

function egressDenied() {
  return new Promise(resolve => {
    const socket = createConnection(egressDestination);
    const finish = (denied, reason) => {
      socket.destroy();
      resolve({ denied, reason });
    };
    socket.once("connect", () => finish(false, "connected"));
    socket.once("error", error => finish(error.code === "ENETUNREACH", error.code || "error"));
    socket.setTimeout(1000, () => finish(false, "timeout"));
  });
}

const route = parseRoute();
const component = process.env.TROGONAI_HOSTED_COMPONENT;
const componentPath = component !== undefined && component !== "embedded" && isAbsolute(component) ? component : null;
const digest = await agentDigest();
const componentDigest = componentPath !== null ? await fileDigest(componentPath) : null;
const expectedAgent = expectedDigest("TROGONAI_HOSTED_EXPECTED_AGENT_SHA256");
const expectedComponent = expectedDigest("TROGONAI_HOSTED_EXPECTED_COMPONENT_SHA256");
const egressSelection = process.env.TROGONAI_HOSTED_VERIFY_EGRESS ?? "0";
const verifyEgress = egressSelection === "1";
const egress = verifyEgress ? await egressDenied() : null;
const checks = {
  linux: process.platform === "linux",
  non_root: process.getuid?.() > 0,
  agent: digest !== null,
  agent_digest_matches: digest !== null && expectedAgent.present && expectedAgent.valid &&
    digest === expectedAgent.value,
  loopback_route: route.ok,
  configuration: route.ok,
  proxy_key_present: Boolean(process.env.TROGONAI_HOSTED_PROXY_KEY?.trim()),
  listener: route.ok && await accepting(route.port),
  guest_selection: component === undefined || component === "embedded" ||
    (componentPath !== null && componentDigest !== null),
  component_digest_matches: componentPath === null
    ? (expectedComponent.present ? false : null)
    : componentDigest !== null && componentDigest === expectedComponent.value,
  egress_denied: egress?.denied ?? null,
};
const failures = [];
if (!checks.linux) failures.push("linux");
if (!checks.non_root) failures.push("non_root");
if (!expectedAgent.present) failures.push("expected_agent_digest_missing");
else if (!expectedAgent.valid) failures.push("expected_agent_digest_invalid");
else if (digest === null) failures.push("agent_missing");
else if (digest !== expectedAgent.value) failures.push("agent_digest_mismatch");
if (component !== undefined && component !== "embedded" && componentPath === null) {
  failures.push("component_selection_invalid");
} else if (componentPath === null && expectedComponent.present) {
  failures.push("component_not_selected");
} else if (componentPath !== null && componentDigest === null) {
  failures.push("component_unreadable");
} else if (componentPath !== null && !expectedComponent.present) {
  failures.push("expected_component_digest_missing");
} else if (componentPath !== null && !expectedComponent.valid) {
  failures.push("expected_component_digest_invalid");
} else if (componentPath !== null && componentDigest !== expectedComponent.value) {
  failures.push("component_digest_mismatch");
}
if (!route.ok) failures.push(`configuration_${route.reason}`);
if (!checks.proxy_key_present) failures.push("proxy_key_missing");
if (route.ok && !checks.listener) failures.push("local_proxy_unreachable");
if (!["0", "1"].includes(egressSelection)) failures.push("egress_selection_invalid");
if (verifyEgress && !egress.denied) failures.push(`controlled_egress_${egress.reason}`);
const ready = failures.length === 0;
console.log(JSON.stringify({
  arch: process.arch,
  agent_sha256: digest,
  expected_agent_sha256: expectedAgent.valid ? expectedAgent.value : null,
  component_sha256: componentDigest,
  expected_component_sha256: componentPath !== null && expectedComponent.valid ? expectedComponent.value : null,
  configuration_reason: route.ok ? "valid" : route.reason,
  egress_verification: egress === null ? "not_requested" : egress.reason,
  checks,
  failures,
  ready,
}));
process.exitCode = ready ? 0 : 1;
