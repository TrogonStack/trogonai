/**
 * Mirrors docs/determinism.md § "Safe: recorded values".
 * Type-check with: pnpm run typecheck:samples
 * Run: node --experimental-transform-types docs/samples/determinism-values.ts
 */
import { Client } from "@durable-nats/sdk";
import type { Context } from "@durable-nats/sdk";

export function* safeValues(ctx: Context) {
  const startedAt: number = yield* ctx.now();
  const jitter: number = yield* ctx.random();
  const requestId: string = yield* ctx.uuid();
  return { startedAt, jitter, requestId };
}

const client = Client.local({ group: "determinism" });
client.register("safeValues", safeValues);

const handle = await client.workflows.start("safe-values", "safeValues");
const result = await handle.result();
process.stdout.write(`${JSON.stringify(result)}\n`);
await client.close();
