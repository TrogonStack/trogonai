import assert from "node:assert/strict";
import { fork } from "node:child_process";
import { once } from "node:events";
import { setTimeout as delay } from "node:timers/promises";
import { Client, ObjectTurnLostError } from "@durable-nats/sdk";
import { z } from "zod";
import { connection, withDemo, type Connection } from "../../docs/samples/actor-demo.ts";
import { recordActor } from "../../docs/samples/actor-timeline.ts";
import { issue, lookup, name, operationId, orders } from "./agent.ts";
import { gateway, serve } from "./service.ts";

async function firstWorker() {
  const stopped = new AbortController();
  process.once("disconnect", () => stopped.abort());
  const [raw] = await once(process, "message");
  const { settings, endpoint } = z.object({ settings: connection, endpoint: z.url() }).parse(raw);
  const client = await Client.connect(settings);
  try {
    const result = await orders(client, endpoint, {
      async saved() {
        process.send!("saved");
        return new Promise<never>((_, reject) => stopped.signal.addEventListener("abort", () => reject(stopped.signal.reason)));
      },
    }).runOnce(stopped.signal);
    throw new Error(`OpenCode did not reach the checkpoint (${result?.status}). Check the CLI, model and gateway.`);
  } finally {
    await client.close();
  }
}

async function crash(settings: Connection, endpoint: string) {
  const worker = fork(import.meta.filename, ["worker"], { execArgv: [], timeout: 150_000 });
  const exit = once(worker, "exit");
  const saved = once(worker, "message");
  worker.send({ settings, endpoint });
  const [event] = await Promise.race([saved, exit]);
  if (worker.exitCode === null && worker.signalCode === null) worker.kill("SIGKILL");
  assert.deepEqual(await exit, [null, "SIGKILL"]);
  assert.equal(event, "saved");
}

async function run(client: Client, settings: Connection) {
  const service = await serve(gateway());
  const { endpoint, counts, tracking, receipt } = service;
  const alice = client.actor(name, "alice");
  const record = (event: string) => recordActor(client, name, "alice", event);
  try {
    const track = () => alice.submit("track", lookup, { invocationId: "track" });
    await track();
    await crash(settings, endpoint);
    assert.deepEqual(counts, { model: 2, lookup: 1, ship: 0 });
    assert.equal((await alice.get("track")).checkpointIndex, 1);
    await record("Worker A killed after exporting the session");
    process.stdout.write("Worker A   Checkpointed OpenCode's session. Worker killed.\n");

    const worker = orders(client, endpoint, { receipt });
    const signal = AbortSignal.timeout(120_000);
    let resumed;
    while (!(resumed = await worker.runOnce(signal))) await delay(100, undefined, { signal });
    assert.equal(resumed.attempt, 2);
    assert.equal(resumed.result, tracking);
    assert.equal((await track()).result, tracking);
    assert.deepEqual(counts, { model: 3, lookup: 1, ship: 0 });
    await record("Worker B imported the session and recalled the code");
    process.stdout.write(`Worker B   Recalled ${tracking} in a new OpenCode home without another lookup.\n`);

    const ship = () => alice.submit("ship", issue, { invocationId: "label" });
    await ship();
    const running = worker.runOnce(AbortSignal.timeout(120_000));
    await Promise.race([service.committed, running.then(() => assert.fail("Shipping tool did not run"))]);
    await record("Label issued, reply withheld");
    assert.equal((await alice.cancel("label")).status, "cancelled");
    await assert.rejects(running, ObjectTurnLostError);
    assert.equal((await ship()).status, "cancelled");
    await record("Shipping cancelled before receipt");
    process.stdout.write("Cancelled  The label was issued but OpenCode never got its receipt.\n");

    await alice.submit("reconcile", null, { invocationId: "check-label" });
    const checked = await worker.runOnce();
    assert.equal(checked?.result, receipt(operationId("alice", "label")));
    assert.equal(checked?.status, "succeeded");
    assert.equal(await worker.runOnce(), undefined);
    assert.deepEqual(counts, { model: 4, lookup: 1, ship: 1 });
    await record("Label reconciled by operation ID");
    process.stdout.write(`Verified   ${checked.result}. Four model requests, one lookup and one label.\n`);
  } finally {
    await service.close();
  }
}

if (process.argv[2] === "worker") await firstWorker();
else await withDemo(run);
