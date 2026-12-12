/**
 * Mirrors docs/getting-started.md § "Generator workflows".
 * Run: node --experimental-transform-types docs/samples/onboarding-workflow.ts
 */
import { Client } from "@durable-nats/sdk";
import type { Context } from "@durable-nats/sdk";

const client = Client.local({ group: "wf" });

async function fetchUser(_ctx: unknown, id: unknown) {
  return { id, name: "Alice" };
}

async function sendEmail(_ctx: unknown, user: unknown) {
  return { sent: true };
}

client.register(
  "onboard",
  function* (ctx: Context, userId: unknown) {
    // Each yield* is a durable checkpoint.
    const user: { id: unknown; name: string } = yield* ctx.step(fetchUser, userId);
    const receipt: { sent: boolean } = yield* ctx.step(sendEmail, user);
    return receipt;
  },
);

const handle = await client.workflows.start("onboard-alice", "onboard", ["alice-1"]);
const result = await handle.result();
process.stdout.write(`${JSON.stringify(result)}\n`); // { sent: true }
await client.close();
