import assert from "node:assert/strict";
import { randomInt } from "node:crypto";
import { once } from "node:events";
import { createInterface } from "node:readline/promises";
import { setTimeout as delay } from "node:timers/promises";
import { ObjectTurnLostError, type Client } from "@durable-nats/sdk";
import { z } from "zod";
import { withDemo, type Connection } from "../../docs/samples/actor-demo.ts";
import { recordActor } from "../../docs/samples/actor-timeline.ts";
import { decision, printLabel, session, sessionWorker, waitId } from "./session-agent.ts";
import { interrupt, print, type Event } from "./session-crash.ts";

const show = (line: string) => process.stdout.write(line + "\n");

async function ask() {
  const terminal = createInterface({ input: process.stdin, output: process.stdout });
  try {
    const answer = await terminal.question("A retry may print a duplicate. Type skip or retry > ");
    return decision.parse(answer.trim());
  } finally {
    terminal.close();
  }
}

async function run(client: Client, settings: Connection) {
  const [scripted] = z.array(decision).max(1).parse(process.argv.slice(2));
  const actor = client.actor(session.name, "alice");
  const record = (event: string) => recordActor(client, session.name, "alice", event);
  const submit = (invocationId: string, input: string) => actor.submit("chat", input, { invocationId });
  const history = async () => (await client.object(session, "alice").view("transcript")).history;
  const events: Event[] = [];
  const activity = {
    request() { events.push("request"); },
    prepare() { events.push("prepare"); },
    async streaming() {},
    print(signal: AbortSignal) {
      events.push("command");
      return print(signal, false);
    },
  };
  const worker = sessionWorker(client, activity);

  async function reclaim() {
    const deadline = AbortSignal.timeout(90_000);
    for (;;) {
      const next = await worker.runOnce(deadline);
      if (next) {
        assert.equal(next.attempt, 2);
        return next;
      }
      await delay(100, undefined, { signal: deadline });
    }
  }

  const code = `PKG-${randomInt(100000, 1000000)}`;
  const start = `Copy this fictional shipping code verbatim. Reply with only the code: ${code}`;
  const repeat = "Repeat your previous answer verbatim. Reply with only the code.";
  await submit("start", start);
  assert.equal((await worker.runOnce())?.result, code);
  await record("Saved the opening turn");
  show(`Alice      ${start}`);
  show(`Pi         ${code}`);

  await submit("repeat", repeat);
  show(`Alice      ${repeat}`);
  events.push(...await interrupt(settings, "stream", () => record("First text delta received")));
  await record("Worker killed during streaming");
  assert.deepEqual(await history(), [start, code]);
  show("Stream     Worker killed on the first text delta. Discarded partial output.");
  const resumed = await reclaim();
  assert.equal(resumed.result, code);
  assert.equal((await submit("repeat", repeat)).result, code);
  const committed = [start, code, repeat, code];
  assert.deepEqual(await history(), committed);
  await record("Replacement answered from conversation history");
  show(`Pi         ${code} (attempt ${resumed.attempt})`);

  await submit("cancel", "Repeat the shipping code and write a short story about it.");
  await submit("print", printLabel);
  const cancellable = sessionWorker(client, {
    ...activity,
    async streaming(signal) {
      await record("Cancellation requested during streaming");
      assert.equal((await actor.cancel("cancel")).status, "cancelled");
      if (!signal.aborted) await once(signal, "abort");
    },
  });
  await assert.rejects(cancellable.runOnce(), ObjectTurnLostError);
  assert.equal((await actor.get("cancel")).status, "cancelled");
  assert.deepEqual(await history(), committed);
  await record("Cancelled turn left history unchanged");
  show("Cancelled  In-flight reply discarded. The queued print request can start.");

  events.push(...await interrupt(settings, "command", () => record("Print command interrupted after checkpoint")));
  await record("Worker lost before receipt");
  const waiting = await reclaim();
  assert.equal(waiting.status, "suspended");
  assert.equal(waiting.waitId, waitId);
  assert.equal(await worker.runOnce(), undefined);
  assert.deepEqual(await history(), committed);
  await record("Awaiting a decision before repeating the command");
  show("Unknown    Printer interrupted. No receipt and no automatic retry.");
  const value = scripted ?? await ask();
  assert.equal((await actor.resume("print", { waitId, value })).status, "queued");
  await record(`Operator chose ${value}`);
  const done = await worker.runOnce();
  const expected = value === "retry" ? "PRINTED" : "UNKNOWN";
  assert.equal(done?.status, "succeeded");
  const reply = z.string().parse(done.result);
  assert.ok(reply.toUpperCase().includes(expected));
  assert.equal((await submit("print", printLabel)).result, reply);
  assert.equal(await worker.runOnce(), undefined);
  assert.deepEqual(await history(), [...committed, printLabel, reply]);
  await record("Pi reported the command outcome");
  assert.deepEqual(events, [
    "request", "request", "stream", "request", "request", "request", "prepare", "command",
    ...(value === "retry" ? ["command"] : []), "request",
  ]);
  show(`Pi         ${reply}`);
  const requests = events.filter(item => item === "request").length;
  const commands = events.filter(item => item === "command").length;
  show(`Verified   ${requests} model requests, 1 tool call, ${commands} command ${commands === 1 ? "launch" : "launches"}.`);
}

await withDemo(run);
