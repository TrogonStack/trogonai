/**
 * Mirrors docs/workflows.md § "Registering a generator workflow".
 * Run: node --experimental-transform-types docs/samples/generator-workflow.ts
 */
import { Client } from "@durable-nats/sdk";
import type { Context } from "@durable-nats/sdk";

const client = Client.local({ group: "wf" });

async function step1(_ctx: unknown, x: unknown): Promise<number> {
  return (x as number) * 2;
}

async function step2(_ctx: unknown, x: unknown): Promise<string> {
  return `result: ${x as number}`;
}

client.register(
  "myWorkflow",
  function* (ctx: Context, n: unknown) {
    const doubled: number = yield* ctx.step(step1, n);
    const msg: string = yield* ctx.step(step2, doubled);
    return msg;
  },
);

const handle = await client.workflows.start("wf-1", "myWorkflow", [5]);
const result = await handle.result();
process.stdout.write(`${JSON.stringify(result)}\n`); // "result: 10"
await client.close();
