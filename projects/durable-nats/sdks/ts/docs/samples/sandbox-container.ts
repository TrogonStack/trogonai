import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { randomUUID } from "node:crypto";
import { promisify } from "node:util";
import { z } from "zod";

const exec = promisify(execFile);

async function docker(...args: string[]) {
  const timeout = args[0] === "run" ? 120_000 : 60_000;
  const { stdout } = await exec("docker", args, { timeout, maxBuffer: 64 * 1024 });
  return stdout.trim();
}

const testName = z.string().min(1).max(64);
export const suite = z.enum(["unit", "integration"]);
export const tests = z.array(z.object({ name: testName, passed: z.boolean() })).max(50);
export const findings = z.strictObject({ suite, failures: z.array(testName).max(50) });
const artifact = z.strictObject({ saved: findings, marker: z.uuid() });
export type Storage = "tmpfs" | "volume";

// Only these two fixed programs enter the sandbox. Job data travels as JSON.
const analyze = `
  import { writeFileSync } from "node:fs";
  const { suite, tests, marker } = JSON.parse(process.argv[1]);
  const failures = tests.filter(test => !test.passed).map(test => test.name);
  const saved = { suite, failures };
  writeFileSync("findings", JSON.stringify({ saved, marker }), { flag: "wx" });
  process.stdout.write(JSON.stringify(saved));
`;

const summarize = `
  import { existsSync, readFileSync } from "node:fs";
  const file = existsSync("findings") ? JSON.parse(readFileSync("findings", "utf8")) : null;
  const { suite, failures } = file ? file.saved : JSON.parse(process.argv[1]);
  const summary = suite + ": " + (failures.join(", ") || "all passed");
  process.stdout.write(JSON.stringify({ file, summary }));
`;

export function workspace(storage: Storage) {
  const marker = randomUUID();
  const volume = `durable-nats-demo-${randomUUID()}`;
  // Docker initializes a new volume with the image's writable /tmp permissions.
  const mount = storage === "volume"
    ? `--mount=type=volume,src=${volume},dst=/tmp`
    : "--tmpfs=/tmp:rw,noexec,nosuid,nodev,size=1m,uid=1000,gid=1000";
  return {
    storage,
    start: () => sandbox(mount, marker),
    async [Symbol.asyncDispose]() {
      if (storage === "volume") await docker("volume", "rm", "--force", volume);
    },
  };
}

async function sandbox(mount: string, marker: string) {
  // Docker can create the container and attach its volume before the CLI times out.
  const name = `durable-nats-demo-${randomUUID()}`;
  let id: string;
  try {
    id = z.string().regex(/^[0-9a-f]{64}$/).parse(await docker(
      "run", "--name", name, "--rm", "--detach", "--network=none", "--read-only", "--user=1000:1000",
      "--cap-drop=ALL", "--security-opt=no-new-privileges", "--pids-limit=32",
      "--memory=128m", "--cpus=0.5", "--workdir=/tmp", mount,
      `node:${process.versions.node}-bookworm-slim`, "sleep", "300",
    ));
  } catch (error) {
    await docker("rm", "--force", name);
    throw error;
  }
  let killed = false;
  async function kill() {
    if (killed) return;
    await docker("rm", "--force", id);
    killed = true;
  }
  async function run(program: string, data: unknown): Promise<unknown> {
    const output = await docker("exec", id, "node", "--input-type=module", "-e", program, JSON.stringify(data));
    return JSON.parse(output);
  }
  return {
    async analyze(key: z.infer<typeof suite>, input: z.infer<typeof tests>) {
      const saved = findings.parse(await run(analyze, { suite: key, tests: input, marker }));
      assert.equal(saved.suite, key);
      return saved;
    },
    async summarize(saved: z.infer<typeof findings>) {
      const { file, summary } = z.object({
        file: artifact.nullable(), summary: z.string(),
      }).parse(await run(summarize, saved));
      if (file) assert.deepEqual(file, { saved, marker });
      return { local: file !== null, summary };
    },
    kill,
    [Symbol.asyncDispose]: kill,
  };
}
