import { execFile } from "node:child_process";
import { pipeline } from "node:stream/promises";
import { promisify } from "node:util";
import { z } from "zod";
import { context, placement, runLimitMs } from "./protocol.ts";

export type Placement = z.infer<typeof placement>;

const label = "io.trogonai.durable-factory";
const names = ["quote.mjs", "quote.test.mjs", "review.json", "results.txt"];
const files = z.record(z.string().refine(name => names.includes(name)), z.string().max(16_384))
  .refine(values => Buffer.byteLength(JSON.stringify(values)) <= 65_536);
const exec = promisify(execFile);

async function docker(host: string | undefined, args: string[], input?: string) {
  const flags = host === undefined ? [] : ["--context", context.parse(host)];
  const env = { ...process.env };
  if (host !== undefined) {
    delete env.DOCKER_HOST;
    delete env.DOCKER_CONTEXT;
  }
  const command = exec("docker", [...flags, ...args], {
    env, timeout: args[0] === "run" ? 120_000 : 30_000, maxBuffer: 128 * 1024,
  });
  const [{ stdout }] = await Promise.all([command, pipeline([input ?? ""], command.child.stdin!)]);
  return stdout.trim();
}

export async function hostId(host?: string) {
  return z.string().regex(/^[\w:-]+$/).parse(await docker(host, ["info", "--format", "{{.ID}}"]));
}

async function ownedVolume({ context, volume }: Placement) {
  const listed = await docker(context, ["volume", "ls", "-q", "--filter", `label=${label}=${volume}`]);
  return listed.split("\n").includes(volume);
}

export async function cleanupVolume(input: Placement) {
  const p = placement.parse(input);
  if (p.storage === "volume" && await ownedVolume(p)) {
    await docker(p.context, ["volume", "rm", "--force", p.volume]);
  }
}

export async function cleanupBox(input: Placement) {
  await removeBox(placement.parse(input));
}

async function removeBox(p: Placement, expected?: string) {
  const id = await docker(p.context, [
    "ps", "-aq", "--no-trunc", "--filter", `name=^/${p.name}$`, "--filter", `label=${label}=${p.volume}`,
  ]);
  if (!id || (expected && id !== expected)) return;
  await docker(p.context, ["rm", "--force", z.string().regex(/^[0-9a-f]{64}$/).parse(id)]);
}

// Files cross Docker contexts as bounded data. The project never mounts a host path.
const write = `
  import { readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
  const data = JSON.parse(readFileSync(0, "utf8"));
  for (const [name, value] of Object.entries(data)) {
    const staged = name + ".partial";
    rmSync(staged, {force: true});
    writeFileSync(staged, value, {flag: "wx"});
    renameSync(staged, name);
  }
`;

const read = `
  import { lstatSync, readFileSync } from "node:fs";
  const files = {};
  for (const name of ${JSON.stringify(names)}) {
    const file = lstatSync(name, {throwIfNoEntry: false});
    if (!file) continue;
    if (!file.isFile() || file.size > 65536) throw new Error("Invalid project file");
    files[name] = readFileSync(name, "utf8");
  }
  process.stdout.write(JSON.stringify(files));
`;

export async function startBox(input: Placement) {
  const p = placement.parse(input);
  if (p.storage === "volume") {
    // Docker silently returns an existing volume even if the requested label differs.
    await docker(p.context, ["volume", "create", "--label", `${label}=${p.volume}`, p.volume]);
    if (!await ownedVolume(p)) throw new Error("Refusing a volume outside this demo");
  }
  const mount = p.storage === "volume"
    ? `--mount=type=volume,src=${p.volume},dst=/tmp`
    : "--tmpfs=/tmp:rw,noexec,nosuid,nodev,size=1m,uid=1000,gid=1000";
  const id = z.string().regex(/^[0-9a-f]{64}$/).parse(await docker(p.context, [
    "run", "--name", p.name, "--label", `${label}=${p.volume}`, "--rm", "--detach",
    "--network=none", "--read-only", "--user=1000:1000", "--cap-drop=ALL",
    "--security-opt=no-new-privileges", "--pids-limit=32", "--memory=128m", "--cpus=0.5",
    // Let a paused inspector use the full run budget before the container reaps itself.
    "--workdir=/tmp", mount, `node:${process.versions.node}-bookworm-slim`, "sleep", String(runLimitMs / 1000 + 60),
  ]));
  const kill = () => removeBox(p, id);
  return {
    async write(values: Record<string, string>) {
      const data = JSON.stringify(files.parse(values));
      await docker(p.context, ["exec", "-i", id, "node", "--input-type=module", "-e", write], data);
    },
    async read() {
      const output = await docker(p.context, ["exec", id, "node", "--input-type=module", "-e", read]);
      return files.parse(JSON.parse(output));
    },
    async runTests() {
      const output = await docker(p.context, [
        "exec", id, "node", "--test", "--test-reporter=tap", "--test-timeout=10000", "quote.test.mjs",
      ]);
      // Elapsed times vary across hosts and must stay out of the artifact digest.
      const lines = output.split("\n");
      const count = Number(lines.find(line => line.startsWith("# tests "))?.slice(8));
      if (!count || !lines.includes(`# pass ${count}`) || !lines.includes("# fail 0")) {
        throw new Error("Expected a complete, passing test run");
      }
      return z.string().max(16_384).parse(lines.filter(line =>
        /^(ok \d+ - |# (tests|pass|fail) \d+$)/.test(line)).join("\n"));
    },
    kill,
    [Symbol.asyncDispose]: kill,
  };
}
