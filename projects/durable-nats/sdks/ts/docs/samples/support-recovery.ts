import assert from "node:assert/strict";
import { fork } from "node:child_process";
import { once } from "node:events";
import { setTimeout as delay } from "node:timers/promises";
import { Client } from "@durable-nats/sdk";
import { z } from "zod";
import { support, supportWorker, type SupportTools } from "./support-agent.ts";

const connection = z.object({ group: z.string(), natsUrl: z.string(), httpUrl: z.string() });
const payment = z.object({ operationId: z.string(), orderId: z.string() });

// Worker A sends the tool request to the provider in the parent process.
// The parent will stop this worker before replying.
async function firstWorker() {
  process.once("disconnect", () => process.exit(1));
  const [settings] = await once(process, "message");
  const client = await Client.connect(connection.parse(settings));
  try {
    const worker = supportWorker(client, {
      async issueRefund(operationId, orderId) {
        process.send!({ operationId, orderId });
        return new Promise<never>(() => {});
      },
      async lookupRefund() { throw new Error("Worker A should start a fresh turn"); },
    });
    await worker.runOnce();
    throw new Error("Worker A stopped before the refund request");
  } finally {
    await client.close();
  }
}

function show(line: string) {
  process.stdout.write(line + "\n");
}

async function run(settings: z.infer<typeof connection>) {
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

  const client = await Client.connect(settings);
  try {
    const alice = client.actor(support.name, "alice");
    const bob = client.actor(support.name, "bob");
    const view = client.object(support, "alice");
    const refund = { action: "refund", orderId: "A17", text: "Please refund order A17." };
    const followUp = { action: "history", text: "What was my receipt?" };
    const status = { action: "status", orderId: "B42", text: "Where is order B42?" };
    await alice.submit("chat", refund, { invocationId: "refund-1" });
    show("Alice      " + refund.text);

    const workerB = supportWorker(client, provider);
    const workerA = fork(import.meta.filename, ["worker"], { execArgv: [], timeout: 60_000 });
    const exited = once(workerA, "exit");
    try {
      const request = once(workerA, "message");
      workerA.send(settings);
      const [raw] = await Promise.race([
        request,
        exited.then(() => { throw new Error("Worker A exited before calling the tool"); }),
      ]);
      const { operationId, orderId } = payment.parse(raw);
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
    } finally {
      workerA.kill("SIGKILL");
      await exited;
    }
    assert.equal((await exited)[1], "SIGKILL");
    show("Worker A   Killed before saving the receipt. Waiting for its lease to expire.");

    const deadline = AbortSignal.timeout(30_000);
    let recovered = await workerB.runOnce(deadline);
    while (!recovered) {
      await delay(100, undefined, { signal: deadline });
      recovered = await workerB.runOnce(deadline);
    }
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
  } finally {
    await client.close();
  }
}

if (process.argv[2] === "worker") {
  await firstWorker();
} else {
  const { LiveHarness, BINARY_ENV } = await import("../../test/helpers/liveHarness.ts");
  const harness = new LiveHarness({
    env: { [BINARY_ENV]: process.env[BINARY_ENV] },
    docker: { startupTimeoutMs: 60_000 },
  });
  try {
    const { natsUrl, httpUrl, runId } = await harness.start();
    await run({ natsUrl, httpUrl, group: runId });
  } finally {
    await harness.close();
  }
}
