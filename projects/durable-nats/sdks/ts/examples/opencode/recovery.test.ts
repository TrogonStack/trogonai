import assert from "node:assert/strict";
import { test } from "node:test";
import { Client, ObjectTurnLostError } from "@durable-nats/sdk";
import { followUp, issue, lookup, name, operationId, orders } from "./agent.ts";
import { relocate } from "./opencode.ts";
import { serve, type Complete } from "./service.ts";

// Only the streaming model is scripted. OpenCode drives its real session store and MCP client.
function scriptedModel(): Complete {
  return async ({ messages, tools }) => {
    const name = tools?.[0]?.function.name;
    const call = name && messages.at(-1)?.role === "user";
    const previous = messages.find(message => message.role === "tool");
    if (!name) {
      assert.ok(String(messages.at(-1)?.content).includes(followUp));
      assert.ok(previous, "Follow-up request must include the imported tool exchange");
    }
    const delta = call ? {
      tool_calls: [{
        index: 0, id: "test-" + name, type: "function",
        function: { name, arguments: JSON.stringify({ orderId: "A17" }) },
      }],
    } : { content: previous?.content };
    const chunk = {
      id: "chatcmpl-order", object: "chat.completion.chunk", model: "chat", created: 1,
      choices: [{ index: 0, delta: { role: "assistant", ...delta }, finish_reason: call ? "tool_calls" : "stop" }],
    };
    return new Response(`data: ${JSON.stringify(chunk)}\n\ndata: [DONE]\n\n`);
  };
}

test("an imported session recalls the tool result and cancellation leaves a receipt to reconcile", {
  timeout: 70_000,
}, async () => {
  const client = Client.local();
  const service = await serve(scriptedModel());
  try {
    const actor = client.actor(name, "alice");
    const signal = AbortSignal.timeout(60_000);
    const workerA = orders(client, service.endpoint, {
      async saved() { throw new Error("Lost the worker after committing the export"); },
    });
    await actor.submit("track", lookup, { invocationId: "track" });
    assert.equal((await workerA.runOnce(signal))?.checkpointIndex, 1);
    const workerB = orders(client, service.endpoint, {});
    const second = await workerB.runOnce(signal);
    assert.equal(second?.attempt, 2);
    assert.equal(second.result, service.tracking);
    assert.deepEqual(service.counts, { model: 3, lookup: 1, ship: 0 });

    await actor.submit("ship", issue, { invocationId: "label" });
    const executing = workerB.runOnce(signal);
    await Promise.race([service.committed, executing.then(() => assert.fail("No label request"))]);
    assert.equal((await actor.cancel("label")).status, "cancelled");
    await assert.rejects(executing, ObjectTurnLostError);
    await actor.submit("reconcile", null, { invocationId: "unknown" });
    assert.equal((await workerB.runOnce(signal))?.result, "unknown");
    await actor.submit("ship", issue, { invocationId: "another" });
    assert.equal((await workerB.runOnce(signal))?.status, "failed");
    await actor.submit("reconcile", null, { invocationId: "confirmed" });
    const reconciled = await orders(client, service.endpoint, service).runOnce(signal);
    assert.equal(reconciled?.status, "succeeded");
    assert.equal(reconciled.result, service.receipt(operationId("alice", "label")));
    assert.deepEqual(service.counts, { model: 4, lookup: 1, ship: 1 });
  } finally {
    await service.close();
    await client.close();
  }
});

test("reject mixed OpenCode session IDs before import", () => {
  assert.throws(() => relocate({
    info: { id: "ses_a", projectID: "global", version: "1.19.6" },
    messages: [
      { info: { id: "first", role: "user", sessionID: "ses_a" }, parts: [] },
      { info: { id: "second", role: "assistant", sessionID: "ses_b" }, parts: [] },
    ],
  }, "/workspace"));
});
