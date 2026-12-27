import assert from "node:assert/strict";
import { fork } from "node:child_process";
import { randomInt } from "node:crypto";
import { once } from "node:events";
import { createInterface } from "node:readline/promises";
import { Client, OBJECT_COORDINATION_CAPABILITY } from "@durable-nats/sdk";
import { z } from "zod";
import { connection, withDemo, type Connection } from "../../docs/samples/actor-demo.ts";
import { recordActor } from "../../docs/samples/actor-timeline.ts";
import { inspectActor } from "../../docs/samples/inspect-actor.ts";
import { interruptPayment, reclaimPayment } from "../../docs/samples/payment-crash.ts";
import { support, supportWorker } from "../../docs/samples/support-agent.ts";
import { assistant, assistantWorker, decision, directions, followUp, policy, refund, waitId } from "./refund-agent.ts";

const show = (line: string) => process.stdout.write(line + "\n");
const activity = z.object({ requests: z.array(z.string()), quotes: z.number().int() });

async function firstWorker() {
  const lostSupervisor = () => process.exit(1);
  process.once("disconnect", lostSupervisor);
  const [settings] = await once(process, "message");
  const client = await Client.connect(connection.parse(settings));
  const counts = { requests: [] as string[], quotes: 0 };
  try {
    const worker = assistantWorker(client, {
      request(key) { counts.requests.push(key); },
      async quoted() {
        counts.quotes++;
        const ready = once(process, "message");
        process.send!("quoted");
        z.literal("continue").parse((await ready)[0]);
      },
    });
    const pending = await worker.runOnce();
    assert.equal(pending?.waitId, waitId, "Pi must prepare one refund and suspend for review");
    const reply = await worker.runOnce();
    assert.equal(reply?.key, "bob");
    assert.equal(reply.status, "succeeded");
    process.send!(counts);
  } finally {
    await client.close();
    process.off("disconnect", lostSupervisor);
    process.disconnect();
  }
}

async function startConversations(client: Client, settings: Connection) {
  const alice = client.actor(assistant.name, "alice");
  const bob = client.actor(assistant.name, "bob");
  await alice.submit("chat", refund, { invocationId: "refund" });
  show(`Alice      ${refund}`);
  const child = fork(import.meta.filename, ["worker"], { execArgv: [], timeout: 150_000 });
  const exit = once(child, "exit");
  try {
    const quoted = once(child, "message");
    child.send(settings);
    const [event] = await Promise.race([quoted, exit]);
    assert.equal(event, "quoted", "Pi did not call prepare_refund. Check model availability and tool support.");
    await alice.submit("chat", followUp, { invocationId: "next" });
    await bob.submit("chat", policy, { invocationId: "policy" });
    for (const [index, instruction] of directions.entries()) {
      await alice.steer("refund", instruction, { instructionId: `format-${index}` });
    }
    const [active, next] = await inspectActor(alice);
    assert.equal(active?.status, "running");
    assert.equal(active.pendingInstructions, 2);
    assert.equal(next?.status, "queued");
    await recordActor(client, assistant.name, "alice", "Pi is reading the order. Instructions queued.");
    const counted = once(child, "message");
    child.send("continue");
    const [raw] = await Promise.race([counted, exit]);
    const counts = activity.parse(raw);
    assert.deepEqual(await exit, [0, null]);
    return counts;
  } finally {
    if (child.exitCode === null && child.signalCode === null) child.kill();
    await exit;
  }
}

async function ask() {
  const terminal = createInterface({ input: process.stdin, output: process.stdout });
  try {
    return decision.parse((await terminal.question("Alice, authorize $25 for A17? Type approve or deny > ")).trim());
  } finally {
    terminal.close();
  }
}

async function recoverRefund(client: Client, settings: Connection) {
  const ledger = new Map<string, string>();
  const receipt = `R-${randomInt(100000, 1000000)}`;
  await interruptPayment(settings, async ({ operationId, orderId }) => {
    assert.equal(orderId, "A17");
    assert.equal(operationId, "alice/refund");
    assert.equal(ledger.size, 0);
    ledger.set(operationId, receipt);
  });
  show("Payments   Worker killed after the simulated refund committed, before it received the receipt.");
  await recordActor(client, support.name, "alice", "Payment worker killed before receiving the receipt");

  const lookups: string[] = [];
  const replacement = supportWorker(client, {
    async issueRefund() { assert.fail("Repeated the refund"); },
    async lookupRefund(id) {
      lookups.push(id);
      return ledger.get(id);
    },
  });
  const paid = await reclaimPayment(replacement);
  assert.equal(paid.status, "succeeded");
  assert.equal(paid.attempt, 2);
  assert.deepEqual(lookups, ["alice/refund"]);
  assert.equal(ledger.size, 1);
  const [entry] = await inspectActor(client.actor(support.name, "alice"));
  assert.equal(entry?.leaseExpirations, 1);
  await recordActor(client, support.name, "alice", "Replacement found the receipt in the ledger");
  return receipt;
}

async function run(client: Client, settings: Connection) {
  const [scripted] = z.array(decision).max(1).parse(process.argv.slice(2));
  assert.ok((await client.engineInfo()).capabilities.includes(OBJECT_COORDINATION_CAPABILITY));
  const counts = await startConversations(client, settings);
  const alice = client.actor(assistant.name, "alice");
  const [pending, queued] = await inspectActor(alice);
  assert.equal(pending?.waitId, waitId);
  assert.equal(pending.pendingInstructions, 0);
  assert.equal(queued?.status, "queued");
  const view = client.object(assistant, "alice");
  const saved = await view.view("transcript");
  assert.deepEqual(saved.directions, directions);
  assert.equal(saved.history[0], refund);
  show(`Alice      ${saved.history[1]}`);
  const bob = await client.object(assistant, "bob").view("transcript");
  assert.deepEqual(bob.history, [policy, (await client.actor(assistant.name, "bob").get("policy")).result]);
  show(`Bob        ${policy} ${bob.history[1]}`);
  show("Offline    All workers have exited. Alice's next chat is still queued.");
  await recordActor(client, assistant.name, "bob", "Bob finished independently");
  await recordActor(client, assistant.name, "alice", "Waiting for refund approval with all workers offline");
  const retry = await alice.submit("chat", followUp, { invocationId: "next" });
  assert.equal(retry.sequence, queued.sequence);
  const value = scripted ?? await ask();
  assert.equal((await alice.resume("refund", { waitId, value })).status, "queued");
  show(`Decision   ${value} recorded before starting the replacement.`);
  await recordActor(client, assistant.name, "alice", `Offline decision · ${value}`);

  const replacement = assistantWorker(client, {
    request(key) { counts.requests.push(key); },
    async quoted() { counts.quotes++; throw new Error("Repeated the quote"); },
  });
  let result = await replacement.runOnce();
  if (value === "approve") {
    assert.equal(result?.status, "suspended");
    const [waiting] = await inspectActor(alice);
    assert.deepEqual(waiting?.child, { name: support.name, key: "alice", invocationId: "refund" });
    await recordActor(client, assistant.name, "alice", "Waiting for the payment actor");
    const receipt = await recoverRefund(client, settings);
    assert.equal((await alice.get("refund")).status, "queued", "Child settlement must wake Alice");
    await recordActor(client, assistant.name, "alice", "Payment settled. The conversation can continue.");
    result = await replacement.runOnce();
    assert.ok(z.string().parse(result?.result).includes(receipt));
  } else {
    assert.equal(result?.result, "Refund denied.");
    assert.deepEqual((await client.actor(support.name, "alice").inspect()).entries, []);
  }
  assert.equal(result?.status, "succeeded");
  assert.equal(result.attempt, 1);
  show(`Pi         ${result.result}`);
  await recordActor(client, assistant.name, "alice", "Replacement completed the reply");
  const next = await replacement.runOnce();
  assert.equal(next?.invocationId, "next");
  assert.equal(next.result, result.result);
  show(`Alice      ${followUp}`);
  show(`History    ${next.result}`);
  assert.deepEqual((await view.view("transcript")).history, [...saved.history, result.result, followUp, result.result]);
  assert.deepEqual(await client.object(assistant, "bob").view("transcript"), bob);
  assert.equal((await alice.submit("chat", refund, { invocationId: "refund" })).result, result.result);
  assert.equal(await replacement.runOnce(), undefined);
  assert.deepEqual(counts.requests, value === "approve" ? ["alice", "bob", "alice"] : ["alice", "bob"]);
  assert.equal(counts.quotes, 1);
  await inspectActor(alice);
  await recordActor(client, assistant.name, "alice", "Follow-up answered from the saved conversation");
  show(`Verified   ${counts.requests.length} model requests, one quote, ${value === "approve" ? "one refund and one lookup" : "no payment"}.`);
}

if (process.argv[2] === "worker") await firstWorker();
else await withDemo(run);
