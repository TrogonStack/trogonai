import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { Client } from "@durable-nats/sdk";

const client = process.env["DURABLE_NATS_E2E"] === "1"
  ? await Client.connect({
      group: "actor-" + randomUUID(),
      natsUrl: process.env["DURABLE_NATS_URL"] ?? "nats://127.0.0.1:4222",
      httpUrl: process.env["DURABLE_NATS_HTTP_URL"] ?? "http://127.0.0.1:8080",
    })
  : Client.local();

try {
  const counter = client.actor("counter", "alice");
  await counter.submit("add", 3, { invocationId: "a" });
  await counter.submit("add", 4, { invocationId: "b" });

  const worker = client.actorWorker("counter", 0).register("add", async (ctx, amount: number) => {
    if (ctx.progress !== "added") {
      ctx.state += amount;
      await ctx.checkpoint("added");
      if (ctx.invocationId === "a") throw new Error("Simulate a transient failure");
    }
    return ctx.state;
  });

  assert.equal((await worker.runOnce())?.status, "queued");
  assert.equal((await worker.runOnce())?.attempt, 2);
  assert.equal((await worker.runOnce())?.invocationId, "b");
  assert.equal((await counter.get("a")).result, 3);
  assert.equal((await counter.get("b")).result, 7);
  console.log(await counter.get("b"));
} finally {
  await client.close();
}
