import { execFile } from "node:child_process";
import { randomUUID } from "node:crypto";
import { mkdtemp, readFile, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { Client } from "@durable-nats/sdk";
import { describe, expect, it } from "vitest";
import { journal, readHistory } from "../docs/samples/factory/history.ts";
import { advance, artifacts, assignmentFor, empty, identify, output, work } from "../docs/samples/factory/project.ts";
import { jobs, type Job } from "../docs/samples/factory/protocol.ts";

const result = (job: Job) => identify({ job, content: job });
const execute = promisify(execFile);
const main = fileURLToPath(new URL("../docs/samples/factory/main.ts", import.meta.url));

describe("factory recovery", () => {
  it.each(["build", "spec"] as const)("waits for both producers when %s finishes first", first => {
    const graph = structuredClone(empty);
    expect(advance(graph)).toEqual(["build", "spec"]);
    expect(advance(graph, result(first))).toEqual([]);
    expect(() => advance(graph, result(first))).toThrow("Duplicate report");
    expect(() => advance(graph, result("test"))).toThrow("without a corresponding assignment");
    expect(() => assignmentFor(graph, "review")).toThrow();
    expect(advance(graph, result(first === "build" ? "spec" : "build"))).toEqual(["review"]);
    expect(assignmentFor(graph, "review").inputs).toEqual([result("build"), result("spec")]);
    expect(advance(graph, result("review"))).toEqual(["test"]);
    expect(assignmentFor(graph, "test").inputs.map(r => r.job)).toEqual(["build", "spec", "review"]);
    expect(() => work.parse({ job: "test", inputs: [result("build"), result("spec")] })).toThrow();
    expect(advance(graph, result("test"))).toEqual([]);
    expect(graph.assigned).toEqual(jobs);
  });

  it("recovers one publication and refuses a conflicting retry or changed digest", async () => {
    const client = Client.local();
    try {
      const store = artifacts(client, "run");
      const file = { job: "build" as const, content: "module" };
      const original = await store.publish(file);
      expect(await artifacts(client, "run").publish(file)).toEqual(original);
      await expect(store.publish({ ...file, content: "other" })).rejects.toMatchObject({ code: "command_conflict" });
      await expect(store.read(result("build"))).rejects.toThrow("digest mismatch");
      expect(await store.read(original)).toBe("module");
      await expect(artifacts(client, "another").read(original)).rejects.toThrow("one publication");
    } finally {
      await client.close();
    }
  });

  it("keeps a private ordered history and rejects overwrite and missing events", async () => {
    const directory = await mkdtemp(join(tmpdir(), "factory-history-"));
    const path = join(directory, "history.jsonl");
    const meta = { version: 1, runId: randomUUID(), mode: "offline", storage: "tmpfs" } as const;
    try {
      using history = journal(directory, meta, () => {});
      history.record({ task: "build", attempt: 1, kind: "claimed", detail: "Building" });
      history.record({ task: "build", attempt: 1, kind: "interrupted", detail: "Stopped" });
      expect(() => journal(directory, meta, () => {})).toThrow();
      expect(readHistory(path)).toEqual({ ...meta, events: history.events });
      if (process.platform !== "win32") expect((await stat(path)).mode & 0o077).toBe(0);
      const replay = await execute(process.execPath, [main, "replay", path]);
      expect(replay.stdout).toContain("Building");
      expect(replay.stdout).toContain("Stopped");
      await writeFile(path, JSON.stringify(meta) + "\n" + JSON.stringify(history.events[1]));
      expect(() => readHistory(path)).toThrow("Missing or reordered event");
    } finally {
      await rm(directory, { force: true, recursive: true });
    }
  });
});

describe.skipIf(process.env.DURABLE_NATS_E2E !== "1")("factory on JetStream", () => {
  it.each(["tmpfs", "volume"])("recovers lost dispatch and publication acknowledgements with %s", async storage => {
    const root = await mkdtemp(join(tmpdir(), "factory-result-"));
    const directory = join(root, "run");
    try {
      await execute(process.execPath, [main, "--plain", "--output", directory, "--storage", storage], { timeout: 150_000 });
      const { events } = readHistory(join(directory, "history.jsonl"));
      expect(events.filter(e => e.kind === "interrupted").map(e => e.task))
        .toEqual(["coordinator", "coordinator", "build", "test"]);
      expect(events.filter(e => e.kind === "claimed" && e.invocationId === "start").map(e => e.attempt))
        .toEqual([1, 2, 3]);
      for (const name of jobs) {
        const own = events.filter(e => e.task === name);
        const content = await readFile(join(directory, output[name]), "utf8");
        const digest = identify({ job: name, content }).digest;
        const replay = name === "build" || name === "test";
        expect(own.filter(e => e.kind === "executing")).toHaveLength(1);
        expect(own.filter(e => e.kind === "published").map(e => e.digest))
          .toEqual(replay ? [digest, digest] : [digest]);
        if (replay) expect(own.find(e => e.kind === "restored")?.detail)
          .toContain(storage === "tmpfs" ? "empty workspace" : "retained volume");
        expect(own.at(-1)).toMatchObject({ kind: "verified", digest });
      }
      expect(events.at(-1)).toMatchObject({ kind: "verified", task: "coordinator" });
      const audit = JSON.parse(await readFile(join(directory, "inboxes.json"), "utf8"));
      expect(audit[0].entries).toHaveLength(5);
      expect(audit[0].entries[0]).toMatchObject({ invocationId: "start", leaseExpirations: 2 });
      expect(await readFile(join(directory, "results.txt"), "utf8")).toContain("# pass 4");
    } finally {
      await rm(root, { force: true, recursive: true });
    }
  }, 180_000);
});
