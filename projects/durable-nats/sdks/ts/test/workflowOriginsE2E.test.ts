import { describe, expect, it } from "vitest";
import { Client } from "../src/client.js";
import { defaultCodec } from "../src/codec.js";
import { Worker } from "../src/worker.js";
import { withLiveEngine } from "./helpers/liveHarness.ts";

describe.skipIf(process.env["DURABLE_NATS_E2E"] !== "1")("workflow origins", () => {
  it("isolates the same task ID and group across origin namespaces", async (context) => {
    await withLiveEngine(context, async ({ natsUrl, httpUrl }) => {
      const group = "payments";
      const id = "invoice";
      const pairs = await Promise.all(["east", "west"].map(async (origin) => {
        const worker = await Worker.connect({
          group, origin, url: natsUrl, pid: origin, workflowOrigins: true, unversionedQueue: true,
        });
        worker.register("identify", async () => origin, { version: "v1" });
        const client = await Client.connect({ group, origin, natsUrl, httpUrl });
        return { worker, client, origin };
      }));
      try {
        await Promise.all(pairs.map(({ worker }) => worker.start()));
        await Promise.all(pairs.map(async ({ worker, client, origin }) => {
          const subject = Worker.workflowSubject(origin, group);
          expect(worker.subscriptionSubjectsForTest()[0]?.subject).toBe(`${subject}.v1`);
          const scoped = client.forWorkflow(id);
          const handle = await scoped.workflows.start(id, "identify", [], { version: "v1" });
          expect(await handle.result()).toBe(origin);
          expect((await scoped.workflows.get(id)).tags["workflow:target"]).toBe(`nats://${subject}`);
        }));
      } finally {
        await Promise.all(pairs.flatMap(({ worker, client }) => [worker.stop(), client.close()]));
      }
    });
  });

  it("resumes a root on the same origin after a remote child and a timer", async (context) => {
    await withLiveEngine(context, async ({ natsUrl, httpUrl }) => {
      const group = "fulfillment";
      const origin = "sales";
      const worker = await Worker.connect({
        url: natsUrl, group, origin, pid: "dispatch", workflowOrigins: true,
      });
      let charges = 0;
      worker.register("charge", async () => ++charges);
      worker.register("ship", function* (ctx) {
        const receipt = yield* ctx.rpc("charge");
        yield* ctx.sleep(100);
        return receipt;
      });
      const client = await Client.connect({ natsUrl, httpUrl, group, origin });
      try {
        await worker.start();
        const id = Client.workflowId("cart.東京");
        const handle = await client.forWorkflow(id).workflows.start(id, "ship");
        expect(await handle.result()).toBe(1);
        expect((await client.forWorkflow(id).promises.get(`${id}.0`)).state).toBe("resolved");
        await expect(client.workflows.get(id)).rejects.toMatchObject({ response: { head: { status: 404 } } });
        expect(charges).toBe(1);
      } finally {
        await worker.stop();
        await client.close();
      }
    });
  });

  it("retains one-step roots beyond the shared-origin limit and deduplicates after reconnect", async (context) => {
    await withLiveEngine(context, async ({ natsUrl, httpUrl }) => {
      const group = "scoped-workers";
      const origin = "orders";
      const connect = () => Client.connect({ group, origin, natsUrl, httpUrl });
      const worker = await Worker.connect({
        url: natsUrl, group, origin, pid: "scoped-pid",
        workflowOrigins: true, unversionedQueue: true, maxConcurrency: 16,
      });
      let calls = 0;
      worker.register("seq", function* (ctx, value) {
        return yield* ctx.step(async function record() {
          calls++;
          return value;
        });
      });
      const idFor = (i: number) => Client.workflowId(`order.${i}`);
      let client = await connect();
      try {
        await worker.start();
        for (let offset = 0; offset < 800; offset += 16) {
          await Promise.all(Array.from({ length: 16 }, async (_, index) => {
            const value = offset + index;
            const id = idFor(value);
            const handle = await client.forWorkflow(id).workflows.start(id, "seq", [value]);
            expect(await handle.result()).toBe(value);
          }));
        }
        expect(worker.resourceCountsForTest().deliverySubscriptions).toBe(1);
        await expect(client.workflows.get(idFor(0))).rejects.toMatchObject({
          response: { head: { status: 404 } },
        });
        await client.close();
        client = await connect();
        for (const value of [0, 757, 799]) {
          const id = idFor(value);
          const scoped = client.forWorkflow(id);
          const root = await scoped.workflows.get(id);
          expect(root.state).toBe("resolved");
          expect(defaultCodec.decode(root.value!)).toBe(value);
          expect((await scoped.promises.get(`${id}.0`)).state).toBe("resolved");
          const retry = await scoped.workflows.start(id, "seq", [-1]);
          expect(await retry.result()).toBe(value);
        }
        expect(calls).toBe(800);
      } finally {
        await worker.stop();
        await client.close();
      }
    });
  }, 300_000);
});
