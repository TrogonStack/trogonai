import assert from "node:assert/strict";
import { fork } from "node:child_process";
import { once } from "node:events";
import { createInterface } from "node:readline/promises";
import { ActorTerminalError, Client } from "@durable-nats/sdk";
import { z } from "zod";
import { connection, withDemo, type Connection } from "./actor-demo.ts";
import { recordActor } from "./actor-timeline.ts";

const decision = z.enum(["approve", "deny"]);
const request = z.object({ order: z.literal("A17"), amount: z.literal(25) });
const waitId = "review-A17-1";
const conflict = z.object({
  response: z.object({ head: z.object({ status: z.literal(409) }), data: z.string().includes("not_suspended") }),
});
const staleWait = (error: unknown) => conflict.safeParse(error).success;

function refunds(client: Client) {
  return client.actorWorker("refunds", { authorized: 0 })
    .register("review", async (ctx, input) => {
      const { amount } = request.parse(input);
      if (ctx.resumeValue === undefined) return ctx.suspend(waitId);

      const answer = decision.safeParse(ctx.resumeValue);
      if (!answer.success) throw new ActorTerminalError("Expected an approval decision");
      if (answer.data === "approve") ctx.state.authorized += amount;
      return answer.data;
    })
    .register("balance", ctx => ctx.state.authorized);
}

async function suspendAndExit(settings: Connection) {
  const worker = fork(import.meta.filename, ["worker"], { execArgv: [], timeout: 60_000 });
  const exit = once(worker, "exit");
  worker.send(settings);
  assert.deepEqual(await exit, [0, null], "The first worker must exit cleanly before approval");
}

async function ask() {
  const terminal = createInterface({ input: process.stdin, output: process.stdout });
  try {
    return decision.parse((await terminal.question("Authorize $25 for A17? Type approve or deny > ")).trim());
  } finally {
    terminal.close();
  }
}

if (process.argv[2] === "worker") {
  const [settings] = await once(process, "message");
  const client = await Client.connect(connection.parse(settings));
  try {
    const pending = await refunds(client).runOnce();
    assert.equal(pending?.status, "suspended");
    assert.equal(pending.waitId, waitId);
  } finally {
    await client.close();
  }
} else {
  const [scripted] = z.array(decision).max(1).parse(process.argv.slice(2));
  await withDemo(async (client, settings) => {
    const actor = client.actor("refunds", "alice");
    const record = (event: string) => recordActor(client, "refunds", "alice", event);
    const input = { order: "A17", amount: 25 };
    await actor.submit("review", input, { invocationId: "refund", maxAttempts: 1 });
    await suspendAndExit(settings);
    process.stdout.write("Worker A exited. The refund is waiting and no worker is running.\n");

    await actor.submit("balance", {}, { invocationId: "next" });
    await assert.rejects(actor.resume("refund", { waitId: "old-review", value: "approve" }), staleWait);
    const pending = await actor.get("refund");
    assert.equal(pending.status, "suspended");
    assert.equal(pending.waitId, waitId);
    await record("Worker A exited. Awaiting approval.");
    const value = scripted ?? await ask();
    const resumed = await actor.resume("refund", { waitId, value });
    assert.equal(resumed.status, "queued");
    await record(`Decision recorded offline · ${value}`);
    await assert.rejects(actor.resume("refund", { waitId, value }), staleWait);
    assert.equal((await actor.get("next")).status, "queued");
    process.stdout.write(`Decision recorded offline: ${value}. Starting worker B.\n`);

    const replacement = refunds(client);
    const reviewed = await replacement.runOnce();
    assert.equal(reviewed?.invocationId, "refund");
    assert.equal(reviewed.attempt, 1);
    assert.equal(reviewed.status, "succeeded");
    assert.equal(reviewed.result, value);
    await record("Worker B completed the review");
    const balance = await replacement.runOnce();
    assert.equal(balance?.invocationId, "next");
    assert.equal(balance.result, value === "approve" ? input.amount : 0);
    await record(`Worker B read the balance · $${balance.result}`);
    assert.equal(await replacement.runOnce(), undefined);
    process.stdout.write(`Worker B finished the original attempt, then read the authorized balance of $${balance.result}.\n`);
  });
}
