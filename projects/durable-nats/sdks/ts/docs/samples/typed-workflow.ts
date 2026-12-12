/**
 * Typed workflow definitions shared by a worker, a client, and a child call.
 * Type-check with: pnpm run typecheck:samples
 * Run with a live engine: DURABLE_NATS_E2E=1 node --experimental-transform-types docs/samples/typed-workflow.ts
 */
import assert from "node:assert/strict";
import { Client, Worker, defineWorkflow } from "@durable-nats/sdk";

interface PriceInput {
  quantity: number;
  unitPrice: number;
}

function isPriceInput(input: unknown): input is PriceInput {
  if (typeof input !== "object" || input === null) return false;
  const candidate = input as Record<string, unknown>;
  return typeof candidate["quantity"] === "number"
    && typeof candidate["unitPrice"] === "number";
}

const priceOrder = defineWorkflow({
  name: "typed.priceOrder",
  validate: isPriceInput,
  handler: async (_ctx, input) => ({
    total: input.quantity * input.unitPrice,
  }),
});

const processOrder = defineWorkflow({
  name: "typed.processOrder",
  handler: function* (ctx, input: {
    orderId: string;
    quantity: number;
    unitPrice: number;
  }) {
    const priced = yield* ctx.rpc(priceOrder, {
      quantity: input.quantity,
      unitPrice: input.unitPrice,
    });
    return { orderId: input.orderId, total: priced.total };
  },
});

async function main(): Promise<void> {
  const natsUrl = process.env["NATS_URL"] ?? "nats://127.0.0.1:4222";
  const httpUrl = process.env["DURABLE_NATS_HTTP_URL"] ?? "http://127.0.0.1:8080";
  const group = "typed-workflows";

  const worker = await Worker.connect({
    url: natsUrl,
    group,
    pid: "typed-worker",
  });
  const client = await Client.connect({
    natsUrl,
    httpUrl,
    group,
    pid: "typed-client",
  });

  try {
    worker.register(priceOrder);
    worker.register(processOrder);
    await worker.start();

    const handle = await client.workflows.start(
      `typed-order-${Date.now()}`,
      processOrder,
      { orderId: "order-1", quantity: 2, unitPrice: 1_250 },
    );
    const result = await handle.result();

    assert.deepEqual(result, { orderId: "order-1", total: 2_500 });
    process.stdout.write(`typed-workflow sample passed: ${JSON.stringify(result)}\n`);
  } finally {
    await client.close();
    await worker.stop();
  }
}

if (process.env["DURABLE_NATS_E2E"] === "1") {
  await main();
}
