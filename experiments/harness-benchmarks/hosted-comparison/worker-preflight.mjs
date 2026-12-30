// Run inside the worker container. Never print the registry, its key or proxy responses.
import { constants, createReadStream } from "node:fs";
import { access, stat } from "node:fs/promises";
import { createHash } from "node:crypto";
import { isAbsolute, join } from "node:path";
import { createConnection } from "node:net";

async function available(path, mode) {
  try {
    await access(path, mode);
    return (await stat(path)).isFile();
  } catch {
    return false;
  }
}

async function agentDigest() {
  for (const directory of (process.env.PATH || "").split(":")) {
    if (!isAbsolute(directory)) continue;
    const path = join(directory, "trogonai-agent");
    if (await available(path, constants.X_OK | constants.R_OK)) {
      const hash = createHash("sha256");
      for await (const chunk of createReadStream(path)) hash.update(chunk);
      return hash.digest("hex");
    }
  }
  return null;
}

function routePort() {
  try {
    const registry = JSON.parse(process.env.TROGONAI_HOSTED_PROVIDER);
    if (!registry || typeof registry !== "object" || Array.isArray(registry)) return null;
    const providers = Object.values(registry);
    const [route] = providers;
    if (providers.length !== 1 || typeof route.base_url !== "string" ||
        !["bearer", "x-api-key"].includes(route.auth.type) ||
        route.auth.env !== "TROGONAI_HOSTED_PROXY_KEY" ||
        typeof route.model_metadata !== "object" || Array.isArray(route.model_metadata) ||
        Object.keys(route.model_metadata).length !== 1 ||
        !["openai-chat-completions", "openai-responses", "anthropic-messages"].includes(route.protocol)) return null;
    const match = /^http:\/\/127\.0\.0\.1:([1-9][0-9]{0,4})\/v1$/.exec(route.base_url);
    return match && Number(match[1]) <= 65535 ? Number(match[1]) : null;
  } catch {
    return null;
  }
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

const port = routePort();
const component = process.env.TROGONAI_HOSTED_COMPONENT;
const digest = await agentDigest();
const checks = {
  linux: process.platform === "linux",
  non_root: process.getuid?.() > 0,
  agent: digest !== null,
  loopback_route: port !== null,
  proxy_key_present: Boolean(process.env.TROGONAI_HOSTED_PROXY_KEY),
  listener: port !== null && await accepting(port),
  guest_selection: component === undefined || component === "embedded" ||
    (isAbsolute(component) && await available(component, constants.R_OK)),
};
const ready = Object.values(checks).every(Boolean);
console.log(JSON.stringify({ arch: process.arch, agent_sha256: digest, checks, ready }));
process.exitCode = ready ? 0 : 1;
