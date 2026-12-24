import assert from "node:assert/strict";
import type { Client } from "@durable-nats/sdk";
import { withDemo, type Connection } from "./actor-demo.ts";
import { interruptPayment, reclaimPayment } from "./payment-crash.ts";
import { support, supportWorker, type SupportTools } from "./support-agent.ts";

function show(line: string) {
  process.stdout.write(line + "\n");
}

async function run(client: Client, settings: Connection) {
  // This simulated provider lives outside the worker being killed.
  const refunds: Array<{ operationId: string; orderId: string; receipt: string }> = [];
  const lookups: string[] = [];
  const provider: SupportTools = {
    async issueRefund(operationId, orderId) {
      const receipt = "R-" + (refunds.length + 1);
      refunds.push({ operationId, orderId, receipt });
      return receipt;
    },
    async lookupRefund(operationId) {
      lookups.push(operationId);
      return refunds.find(refund => refund.operationId === operationId)?.receipt;
    },
  };

  const alice = client.actor(support.name, "alice");
  const bob = client.actor(support.name, "bob");
  const view = client.object(support, "alice");
  const refund = { action: "refund", orderId: "A17", text: "Please refund order A17." };
  const followUp = { action: "history", text: "What was my receipt?" };
  const status = { action: "status", orderId: "B42", text: "Where is order B42?" };
  await alice.submit("chat", refund, { invocationId: "refund-1" });
  show("Alice      " + refund.text);

  const workerB = supportWorker(client, provider);
  await interruptPayment(settings, async ({ operationId, orderId }) => {
    const receipt = await provider.issueRefund(operationId, orderId);
    show(`Payments   Refund ${receipt} committed. Worker A has no reply yet.`);
    const snapshot = await view.view("transcript");
    assert.deepEqual(snapshot, { history: [], pending: refund.text });
    show(`View       Alice's pending request is “${snapshot.pending}”`);
    await alice.submit("chat", followUp, { invocationId: "follow-up" });
    await bob.submit("chat", status, { invocationId: "status" });
    const independent = await workerB.runOnce();
    assert.equal(independent?.key, "bob");
    assert.equal(independent.result, "Order B42 has shipped.");
    assert.deepEqual(await client.object(support, "bob").view("transcript"), {
      history: [status.text, independent.result],
    });
    assert.equal((await alice.get("follow-up")).status, "queued");
    show(`Bob        ${status.text}`);
    show(`Support    ${independent.result} Alice's next message is still queued.`);
  });
  show("Worker A   Killed before saving the receipt. Waiting for its lease to expire.");

  const recovered = await reclaimPayment(workerB);
  assert.equal(recovered.invocationId, "refund-1");
  assert.equal(recovered.attempt, 2);
  assert.equal(recovered.status, "succeeded");
  assert.deepEqual(lookups, ["alice/refund-1"]);
  const answer = "Refunded order A17. Receipt R-1.";
  assert.equal(recovered.result, answer);
  show(`Worker B   Recovered on attempt ${recovered.attempt} by looking up ${lookups[0]}.`);
  show("Support    " + recovered.result);

  const next = await workerB.runOnce();
  assert.equal(next?.invocationId, "follow-up");
  const reply = `My previous reply was “${answer}”`;
  const history = [refund.text, answer, followUp.text, reply];
  assert.equal(next.result, reply);
  assert.deepEqual(await view.view("transcript"), { history });
  show(`Alice      ${followUp.text}`);
  show(`Support    ${next.result}`);
  const retry = await alice.submit("chat", refund, { invocationId: "refund-1" });
  assert.deepEqual(retry.result, recovered.result);
  assert.equal(await workerB.runOnce(), undefined);
  assert.deepEqual(refunds, [{ operationId: "alice/refund-1", orderId: "A17", receipt: "R-1" }]);
  show(`Verified   ${refunds.length} refund, ${lookups.length} receipt lookup, no work left after resubmission.`);
}

await withDemo(run);
