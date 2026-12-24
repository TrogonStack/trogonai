import assert from "node:assert/strict";
import { fork } from "node:child_process";
import { randomInt } from "node:crypto";
import { once } from "node:events";
import { setTimeout as delay } from "node:timers/promises";
import { Client } from "@durable-nats/sdk";
import { connection, withDemo, type Connection } from "../../docs/samples/actor-demo.ts";
import { piWorker, shipments, trackingCode } from "./agent.ts";

async function firstWorker() {
  process.once("disconnect", () => process.exit(1));
  const [settings] = await once(process, "message");
  const client = await Client.connect(connection.parse(settings));
  try {
    const attempt = await piWorker(client, {
      request() { process.send!("request"); },
      tool() { process.send!("tool"); },
      async checkpointed() {
        process.send!("saved");
        // Don't race the supervisor by starting another model call.
        await new Promise<never>(() => {});
      },
    }).runOnce();
    throw new Error(`Worker A stopped before checkpointing (${attempt?.status}). Check the gateway and model.`);
  } finally {
    await client.close();
  }
}

async function crashAfterTool(settings: Connection) {
  const child = fork(import.meta.filename, ["worker"], { execArgv: [], timeout: 90_000 });
  const exit = once(child, "exit");
  const events: unknown[] = [];
  child.on("message", event => {
    events.push(event);
    if (event === "saved") child.kill("SIGKILL");
  });
  child.send(settings);
  const [, signal] = await exit;
  assert.equal(signal, "SIGKILL", "Worker A did not reach the tool checkpoint");
  assert.deepEqual(events, ["request", "tool", "saved"]);
}

async function run(client: Client, settings: Connection) {
  // Only the tool can read this order's randomly generated tracking code.
  const code = trackingCode.parse(`PKG-${randomInt(100000, 1000000)}`);
  await client.object(shipments, "A17").call("ship", code);
  const alice = client.actor("shipping-agent", "alice");
  const question = "What is the tracking code for order A17?";
  const submit = () => alice.submit("chat", question, { invocationId: "track" });
  await submit();
  process.stdout.write("Alice      What is the tracking code for order A17?\n");
  await crashAfterTool(settings);
  const saved = await alice.get("track");
  assert.equal(saved.attempt, 1);
  assert.equal(saved.checkpointIndex, 1);
  process.stdout.write("Worker A   Killed after saving Pi's tool call and result.\n");

  const events: string[] = [];
  const replacement = piWorker(client, {
    request() { events.push("request"); },
    tool() { events.push("tool"); },
    async checkpointed() { assert.fail("Repeated the tool turn"); },
  });
  const deadline = AbortSignal.timeout(90_000);
  let result = await replacement.runOnce(deadline);
  while (!result) {
    await delay(100, undefined, { signal: deadline });
    result = await replacement.runOnce(deadline);
  }
  assert.equal(result.invocationId, "track");
  assert.equal(result.attempt, 2);
  assert.equal(result.status, "succeeded", "Pi must answer with the exact code returned by the tool");
  assert.equal(result.result, code);
  assert.equal((await submit()).result, code);
  assert.equal(await replacement.runOnce(), undefined);
  assert.deepEqual(events, ["request"]);
  process.stdout.write(`Worker B   Pi continued from the tool result and answered ${code}.\n`);
  process.stdout.write("Verified   Two model requests, one tool execution, same answer on resubmission.\n");
}

if (process.argv[2] === "worker") await firstWorker();
else await withDemo(run);
