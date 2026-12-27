import assert from "node:assert/strict";
import { Client } from "@durable-nats/sdk";
import { recordActor } from "./actor-timeline.ts";
import { support, supportWorker, type SupportTools } from "./support-agent.ts";

// A lost reply leaves the same checkpoint whether the provider can confirm the refund or not.
async function lostReply(receiptVisible: boolean) {
  const client = Client.local();
  try {
    const alice = client.actor(support.name, "alice");
    const scenario = receiptVisible ? "Receipt available" : "Receipt missing";
    const record = (event: string) => recordActor(client, support.name, "alice", `${scenario} · ${event}`);
    const refunds: string[] = [];
    const lookups: string[] = [];
    const provider: SupportTools = {
      async issueRefund(operationId) {
        refunds.push(operationId);
        throw new Error("Connection lost before the reply");
      },
      async lookupRefund(operationId) {
        lookups.push(operationId);
        return receiptVisible && refunds.includes(operationId) ? "R-1" : undefined;
      },
    };

    const request = { action: "refund", orderId: "A17", text: "Please refund order A17." };
    await alice.submit("chat", request, { invocationId: "refund-1" });
    await record("New simulation started");
    const first = await supportWorker(client, provider).runOnce();
    assert.equal(first?.status, "queued");
    await record("Worker lost the provider reply");
    assert.deepEqual(first.progress, { operationId: "alice/refund-1", orderId: "A17" });

    const replacement = supportWorker(client, provider);
    const retry = await replacement.runOnce();
    assert.equal(retry?.attempt, 2);
    await record("Replacement checked the ledger");
    const transcript = await client.object(support, "alice").view("transcript");
    if (receiptVisible) {
      assert.equal(retry.status, "succeeded");
      assert.equal(retry.result, "Refunded order A17. Receipt R-1.");
      assert.deepEqual(transcript, { history: [request.text, retry.result] });
      process.stdout.write(`Receipt found     ${retry.result}\n`);
    } else {
      assert.equal(retry.status, "failed");
      assert.deepEqual(transcript, { history: [], pending: request.text });
      await alice.submit("chat", request, { invocationId: "refund-2" });
      assert.equal((await replacement.runOnce())?.status, "failed");
      await record("New refund blocked until reconciliation");
      process.stdout.write("Receipt unknown   Stopped for reconciliation. A fresh refund is blocked.\n");
    }
    assert.deepEqual(refunds, ["alice/refund-1"]);
    assert.deepEqual(lookups, ["alice/refund-1"]);
  } finally {
    await client.close();
  }
}

await lostReply(true);
await lostReply(false);
