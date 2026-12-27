import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { type Client, object } from "@durable-nats/sdk";
import { z } from "zod";
import { job, jobs, receipt, type Job, type Receipt } from "./protocol.ts";

export const output = {
  build: "quote.mjs", spec: "quote.test.mjs", review: "review.json", test: "results.txt",
} as const;

const prerequisites: Record<Job, Job[]> = {
  build: [], spec: [], review: ["build", "spec"], test: ["build", "spec", "review"],
};

export const graph = z.strictObject({
  assigned: z.array(job).max(jobs.length), reports: z.array(receipt).max(jobs.length),
});
export type Graph = z.infer<typeof graph>;
export const empty: Graph = { assigned: [], reports: [] };

export function advance(state: Graph, result?: Receipt): Job[] {
  if (result) {
    assert(state.assigned.includes(result.job), "Report without a corresponding assignment");
    assert(!state.reports.some(r => r.job === result.job), "Duplicate report");
    state.reports.push(result);
  }
  const ready = jobs.filter(task => !state.assigned.includes(task) &&
    prerequisites[task].every(key => state.reports.some(r => r.job === key)));
  state.assigned.push(...ready);
  return ready;
}

const artifact = z.strictObject({ job, content: z.string().min(1).max(16_384) });
export type Artifact = z.infer<typeof artifact>;

export function identify(item: Artifact): Receipt {
  const digest = createHash("sha256").update(output[item.job]).update("\0").update(item.content).digest("hex");
  return { job: item.job, digest };
}

// Command receipts live independently of the worker's checkpoint. A retry with
// different bytes for the same key is a conflict, even after a lost reply.
const store = object({
  name: "factory-artifact",
  initialState: { writes: 0, item: null as Artifact | null },
  handlers: {
    publish(ctx, item: Artifact) {
      ctx.state.item = artifact.parse(item);
      ctx.state.writes++;
      return identify(item);
    },
  },
  views: { read: ctx => ctx.state },
});

export function artifacts(client: Client, run: string) {
  const entry = (name: Job) => client.object(store, run + "-" + name);
  return {
    async publish(item: Artifact) {
      const saved = await entry(item.job).call("publish", item, { commandId: "publish" });
      assert.deepEqual(saved, identify(item));
      return saved;
    },
    async read(expected: Receipt) {
      const { writes, item } = await entry(expected.job).view("read");
      assert.equal(writes, 1, "Expected exactly one publication");
      const saved = artifact.parse(item);
      assert.deepEqual(identify(saved), expected, "Artifact digest mismatch");
      return saved.content;
    },
    async assemble(reports: Receipt[]) {
      const files: Record<string, string> = {};
      for (const result of reports) files[output[result.job]] = await this.read(result);
      return files;
    },
  };
}

export const work = z.strictObject({ job, inputs: z.array(receipt).max(3) }).refine(
  ({ job, inputs }) => inputs.map(r => r.job).join() === prerequisites[job].join(),
  "Wrong project inputs",
);

export function assignmentFor(state: Graph, task: Job) {
  const inputs = prerequisites[task].map(name => state.reports.find(r => r.job === name));
  return work.parse({ job: task, inputs });
}

export const plan = z.strictObject({ ready: z.array(job).max(2) });
export const saved = z.strictObject({ item: artifact, host: z.string() });
