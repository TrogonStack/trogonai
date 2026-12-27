import assert from "node:assert/strict";
import { test, type TestContext } from "node:test";
import { Client, ObjectTurnLostError } from "@durable-nats/sdk";

process.env.PI_BASE_URL = "https://gateway.invalid/v1";
process.env.PI_MODEL = "test";
const { printLabel, session, sessionWorker, waitId } = await import("./session-agent.ts");

function fixture(t: TestContext, replies: string[]) {
  const client = Client.local();
  t.after(() => client.close());
  const actor = client.actor(session.name, "alice");
  const requests: string[] = [];
  t.mock.method(globalThis, "fetch", async (_url: unknown, init: RequestInit) => {
    requests.push(String(init.body));
    const answer = replies.shift();
    assert.ok(answer);
    const tool = answer === "tool";
    const delta = tool ? { tool_calls: [{
      index: 0, id: "call-1", type: "function", function: { name: "prepare_label", arguments: '{"orderId":"A17"}' },
    }] } : { content: answer };
    const chunk = { choices: [{ index: 0, delta, finish_reason: tool ? "tool_calls" : "stop" }] };
    return new Response(`data: ${JSON.stringify(chunk)}\n\ndata: [DONE]\n\n`, {
      headers: { "content-type": "text/event-stream" },
    });
  });
  return { client, actor, requests };
}

test("Pi restores only committed turns after a stream fails or is cancelled", async t => {
  const { client, actor, requests } = fixture(t, ["PKG-123456", "incomplete", "PKG-123456", "cancelled text"]);
  const worker = sessionWorker(client, {
    request() {},
    prepare() { assert.fail(); },
    async print() { assert.fail(); },
    async streaming() {
      if (requests.length === 2) throw new Error("Lost stream");
      if (requests.length === 4) await actor.cancel("cancel");
    },
  });
  const submit = (invocationId: string) => actor.submit("chat", invocationId, { invocationId });
  await submit("start");
  assert.equal((await worker.runOnce())?.result, "PKG-123456");
  await submit("repeat");
  assert.equal((await worker.runOnce())?.status, "queued");
  assert.equal((await worker.runOnce())?.attempt, 2);
  assert.match(requests[2]!, /PKG-123456/);
  assert.doesNotMatch(requests[2]!, /incomplete/);
  await submit("cancel");
  await assert.rejects(worker.runOnce(), ObjectTurnLostError);
  assert.equal((await actor.get("cancel")).status, "cancelled");
  assert.deepEqual((await client.object(session, "alice").view("transcript")).history,
    ["start", "PKG-123456", "repeat", "PKG-123456"]);
});

for (const choice of ["skip", "retry", "lost receipt"] as const) {
  test(`interrupted label command requires consent and consumes it only once (${choice})`, async t => {
    const expected = choice === "retry" ? "PRINTED" : "UNKNOWN";
    const { client, actor, requests } = fixture(t, ["tool", expected]);
    let preparations = 0;
    let launches = 0;
    const worker = sessionWorker(client, {
      request() {},
      prepare() { preparations++; },
      async streaming() {},
      async print() {
        launches++;
        if (launches === 1 || choice === "lost receipt") throw new Error("Interrupted");
        return "PRINTED";
      },
    });
    const submit = () => actor.submit("chat", printLabel, { invocationId: "print" });
    await submit();
    assert.equal((await worker.runOnce())?.status, "queued");
    assert.equal((await worker.runOnce())?.waitId, waitId);
    assert.equal(await worker.runOnce(), undefined);
    assert.equal(launches, 1);
    await actor.resume("print", { waitId, value: choice === "skip" ? "skip" : "retry" });
    if (choice === "lost receipt") assert.equal((await worker.runOnce())?.status, "queued");
    assert.equal((await worker.runOnce())?.result, expected);
    assert.equal((await submit()).result, expected);
    assert.equal(await worker.runOnce(), undefined);
    assert.equal(requests.length, 2);
    assert.equal(preparations, 1);
    assert.equal(launches, choice === "skip" ? 1 : 2);
  });
}
