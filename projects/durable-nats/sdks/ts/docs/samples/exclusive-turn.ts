import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { Client, ObjectTurnTimeoutError, object } from "@durable-nats/sdk";

const client = process.env["DURABLE_NATS_E2E"] === "1"
  ? await Client.connect({
      group: "turn-example",
      natsUrl: process.env["DURABLE_NATS_URL"] ?? "nats://127.0.0.1:4222",
      httpUrl: process.env["DURABLE_NATS_HTTP_URL"] ?? "http://127.0.0.1:8080",
    })
  : Client.local();

let enter!: () => void;
let finish!: () => void;
const entered = new Promise<void>(resolve => { enter = resolve; });
const hold = new Promise<void>(resolve => { finish = resolve; });

const chat = object({
  name: "chat",
  initialState: [] as string[],
  handlers: {},
  exclusiveHandlers: {
    async append(ctx, message: string) {
      if (message === "first") {
        enter();
        await hold;
        ctx.signal.throwIfAborted();
      }
      return ctx.state.push(message);
    },
  },
  views: { history(ctx) { return ctx.state; } },
});

try {
  const run = randomUUID();
  const alice = client.object(chat, run + "/alice");
  const bob = client.object(chat, run + "/bob");
  const first = alice.callExclusive("append", "first", { commandId: "m1" });
  await Promise.race([entered, first]);

  assert.deepEqual(await alice.view("history"), []);
  await assert.rejects(
    alice.callExclusive("append", "busy", { waitTimeoutMs: 0 }),
    ObjectTurnTimeoutError,
  );
  const second = alice.callExclusive("append", "second", { commandId: "m2" });
  assert.equal(await bob.callExclusive("append", "independent"), 1);
  finish();
  assert.deepEqual(await Promise.all([first, second]), [1, 2]);
  assert.equal(await alice.callExclusive("append", "first", { commandId: "m1" }), 1);
  assert.deepEqual(await alice.view("history"), ["first", "second"]);
  console.log({ alice: await alice.view("history"), bob: await bob.view("history") });
} finally {
  finish();
  await client.close();
}
