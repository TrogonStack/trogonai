import { describe, expect, it } from "vitest";
import { Client, Worker, type Context } from "../src/index.js";
import { withLiveEngine } from "./helpers/liveHarness.ts";

describe.skipIf(process.env["DURABLE_NATS_E2E"] !== "1")("remote fan-out", () => {
  it("joins branches from a separate worker group in a shared workflow origin", async (context) => {
    await withLiveEngine(context, async ({ natsUrl, httpUrl }) => {
      const origin = "shipments";
      const options = { url: natsUrl, origin, workflowOrigins: true, unversionedQueue: true };
      const parent = await Worker.connect({ ...options, group: "parent", pid: "parent-1" });
      const branch = await Worker.connect({ ...options, group: "branch", pid: "branch-1" });
      const client = await Client.connect({ origin, group: "parent", natsUrl, httpUrl });
      const id = Client.workflowId("order.1");
      const scoped = client.forWorkflow(id);
      const seen: unknown[] = [];
      parent.register("dispatch", function* (ctx: Context) {
        const remote = ctx.with({ group: "branch" });
        const first = yield* remote.beginRpc<number>("quote", 10);
        const second = yield* remote.beginRpc<number>("quote", 20);
        return [yield* ctx.awaitFuture(first), yield* ctx.awaitFuture(second)];
      });
      branch.register("quote", async (_ctx, value) => {
        seen.push(value);
        return Number(value) + 1;
      });
      try {
        await branch.start();
        await parent.start();
        const handle = await scoped.workflows.start(id, "dispatch", []);
        expect(await handle.result({ timeoutMs: 20_000, pollIntervalMs: 100 })).toEqual([11, 21]);
        expect(seen.sort()).toEqual([10, 20]);
        for (const position of [0, 1]) {
          const child = await scoped.promises.get(`${id}.${position}`);
          expect(child.tags["workflow:target"]).toBe(`nats://${Worker.workflowSubject(origin, "branch")}`);
          expect(child.state).toBe("resolved");
        }
      } finally {
        await Promise.all([parent.stop(), branch.stop(), client.close()]);
      }
    });
  }, 120_000);
});
