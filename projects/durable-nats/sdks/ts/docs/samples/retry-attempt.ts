/**
 * Mirrors docs/workflows.md § "Retry" → `ctx.retryAttempt` and `ctx.attempt`.
 * Run: node --experimental-transform-types docs/samples/retry-attempt.ts
 */
import { Client, Exponential } from "@durable-nats/sdk";

const client = Client.local({ group: "wf-attempt" });

client.register(
  "withAttempt",
  async (ctx) => {
    process.stdout.write(`retryAttempt ${ctx.retryAttempt}, attempt ${ctx.attempt}\n`);
    return ctx.retryAttempt;
  },
  { retry: new Exponential({ maxAttempts: 3, baseDelayMs: 10 }) },
);

const handle = await client.workflows.start("attempt-1", "withAttempt", []);
const result = await handle.result();
process.stdout.write(`${JSON.stringify(result)}\n`); // 0 (succeeds on the first attempt)
await client.close();
