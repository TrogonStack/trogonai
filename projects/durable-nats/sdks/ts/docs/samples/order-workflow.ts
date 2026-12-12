/**
 * Mirrors docs/testing.md § "Testing generator workflows".
 * Run: node --experimental-transform-types docs/samples/order-workflow.ts
 */
import assert from "node:assert/strict";
import { Client } from "@durable-nats/sdk";
import type { Context } from "@durable-nats/sdk";

const client = Client.local({ group: "wf-test" });

client.register("validate", async (_ctx, id: unknown) => id !== null);
client.register("ship", async (_ctx, id: unknown) => ({ shipped: id }));

client.register(
  "orderWorkflow",
  function* (ctx: Context, orderId: unknown) {
    const ok: boolean = yield* ctx.step(
      async (_c, id: unknown) => id !== null,
      orderId,
    );
    if (!ok) return { error: "invalid" };
    return yield* ctx.step(
      async (_c, id: unknown) => ({ shipped: id }),
      orderId,
    );
  },
);

const handle = await client.workflows.start("order-99", "orderWorkflow", ["order-99"]);
const result = await handle.result();

assert.deepEqual(result, { shipped: "order-99" });
process.stdout.write(`order-workflow sample passed: ${JSON.stringify(result)}\n`);
await client.close();
