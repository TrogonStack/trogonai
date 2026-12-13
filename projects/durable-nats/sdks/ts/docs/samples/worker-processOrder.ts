/**
 * Mirrors docs/workflows.md § "Worker".
 * Requires a real NATS server (unlike the other samples, which use
 * `Client.local()`), so execution is gated behind DURABLE_NATS_E2E.
 * It still type-checks on its own via `pnpm run typecheck:samples`.
 *
 * Run: DURABLE_NATS_E2E=1 node --experimental-transform-types docs/samples/worker-processOrder.ts
 */
import { Worker, Exponential } from "@durable-nats/sdk";
import type { Context } from "@durable-nats/sdk";

async function validateOrder(_ctx: unknown, orderId: unknown): Promise<boolean> {
  return orderId !== null;
}

async function shipOrder(_ctx: unknown, orderId: unknown): Promise<boolean> {
  return orderId !== null;
}

async function main(): Promise<void> {
  const worker = await Worker.connect({
    url: "nats://127.0.0.1:4222",
    group: "my-workers",
    pid: "worker-1",
    ttl: 30_000,
  });

  worker.register(
    "processOrder",
    function* (ctx: Context, orderId: unknown) {
      const validated: boolean = yield* ctx.step(validateOrder, orderId);
      if (!validated) return { error: "invalid" };
      const shipped: boolean = yield* ctx.step(shipOrder, orderId);
      return { shipped };
    },
    {
      retry: new Exponential({ maxAttempts: 3, baseDelayMs: 1_000 }),
    },
  );

  await worker.start();
}

if (process.env["DURABLE_NATS_E2E"] === "1") {
  await main();
}
