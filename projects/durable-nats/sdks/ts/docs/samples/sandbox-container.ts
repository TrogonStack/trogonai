import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { z } from "zod";

const exec = promisify(execFile);

async function docker(...args: string[]) {
  const { stdout } = await exec("docker", args, { timeout: 60_000, maxBuffer: 64 * 1024 });
  return stdout.trim();
}

const testName = z.string().min(1).max(64);
export const suite = z.enum(["unit", "integration"]);
export const tests = z.array(z.object({ name: testName, passed: z.boolean() })).max(50);
export const findings = z.object({ suite, failures: z.array(testName).max(50) });

// Only these two fixed programs enter the sandbox. Job data travels as JSON.
const analyze = `
  import { writeFileSync } from "node:fs";
  const { suite, tests } = JSON.parse(process.argv[1]);
  const failures = tests.filter(test => !test.passed).map(test => test.name);
  const output = JSON.stringify({ suite, failures });
  writeFileSync("/work/findings", output, { flag: "wx" });
  process.stdout.write(output);
`;

const summarize = `
  import { existsSync, readFileSync } from "node:fs";
  const local = existsSync("/work/findings");
  const { suite, failures } = JSON.parse(local ? readFileSync("/work/findings", "utf8") : process.argv[1]);
  const summary = suite + ": " + (failures.join(", ") || "all passed");
  process.stdout.write(JSON.stringify({ local, summary }));
`;

export async function sandbox() {
  // The short lifetime also bounds cleanup if the host exits unexpectedly.
  const id = z.string().regex(/^[0-9a-f]{64}$/).parse(await docker(
    "run", "--rm", "--detach", "--network=none", "--read-only", "--user=1000:1000",
    "--cap-drop=ALL", "--security-opt=no-new-privileges", "--pids-limit=32",
    "--memory=128m", "--cpus=0.5", "--tmpfs=/work:rw,noexec,nosuid,nodev,size=1m,uid=1000,gid=1000",
    `node:${process.versions.node}-bookworm-slim`, "sleep", "180",
  ));
  let killed = false;
  async function run(program: string, data: unknown): Promise<unknown> {
    const output = await docker("exec", id, "node", "--input-type=module", "-e", program, JSON.stringify(data));
    return JSON.parse(output);
  }
  return {
    async analyze(key: z.infer<typeof suite>, input: z.infer<typeof tests>) {
      const saved = findings.parse(await run(analyze, { suite: key, tests: input }));
      assert.equal(saved.suite, key);
      return saved;
    },
    async summarize(saved: z.infer<typeof findings>) {
      return z.object({ local: z.boolean(), summary: z.string() }).parse(await run(summarize, saved));
    },
    async kill() {
      await docker("kill", id);
      killed = true;
    },
    async [Symbol.asyncDispose]() {
      if (!killed) await docker("rm", "--force", id);
    },
  };
}
