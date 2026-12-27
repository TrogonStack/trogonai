import assert from "node:assert/strict";
import { once } from "node:events";
import { setTimeout as delay } from "node:timers/promises";
import { Client, type ActorContext } from "@durable-nats/sdk";
import { z } from "zod";
import { generate } from "./agents.ts";
import { hostId, startBox } from "./sandbox.ts";
import {
  advance, artifacts, assignmentFor, empty, graph, identify, output, plan, saved, work, type Graph,
} from "./project.ts";
import { assignment, checkpoint, jobs, receipt, report, role, settings, type Notice, type Settings } from "./protocol.ts";

// The supervisor records the boundary before letting the worker continue. It
// can kill this process while the SDK still owns (and renews) the turn.
async function emit(notice: Notice) {
  const ack = once(process, "message");
  process.send!(checkpoint.parse(notice));
  z.literal("continue").parse((await ack)[0]);
}

const leaseMs = 2000;

function coordinator(client: Client) {
  async function dispatch(ctx: ActorContext<Graph>, input: unknown) {
    const { attempt, key, invocationId } = ctx;
    const task = "coordinator";
    await emit({ task, attempt, invocationId, kind: "claimed", detail: "Claimed " + invocationId.replace(key + "-", "") });
    ctx.state = graph.parse(ctx.state);
    if (!ctx.checkpointIndex) {
      const result = invocationId === "start" ? undefined : receipt.parse(input);
      if (result) {
        assert.equal(invocationId, report(key, result.job));
        await artifacts(client, key).read(result);
      }
      const ready = advance(ctx.state, result);
      await ctx.checkpoint({ ready });
      await emit({ task, attempt, invocationId, kind: "planned", detail: ready.length
        ? "Saved assignments for " + ready.join(" + ") : "Accepted " + invocationId.replace(key + "-", "") });
    } else {
      await emit({ task, attempt, invocationId, kind: "restored", detail: "Resumed " + invocationId.replace(key + "-", "") + " from the saved plan" });
    }

    const { ready } = plan.parse(ctx.progress);
    for (const name of ready) {
      const messageId = assignment(key, name);
      const payload = assignmentFor(ctx.state, name);
      await ctx.send({ messageId, targetName: role(name), targetKey: key, payload });
      const accepted = await client.actor(role(name), key).get(messageId);
      assert.deepEqual(accepted.input, payload);
      await emit({ task: name, attempt: 0, invocationId: messageId, kind: "ready", detail: "Inbox accepted the " + name + " assignment" });
    }
    if (ready.length) {
      await emit({ task, attempt, invocationId, kind: "dispatched", detail: "Confirmed delivery of " + ready.join(" + ") });
    }
    return ctx.state.reports.length === jobs.length;
  }
  return client.actorWorker(role("coordinator"), empty, { leaseMs })
    .register("start", dispatch).register("message", dispatch);
}

function worker(client: Client, config: Settings) {
  const { task, placement, mode, host } = config;
  assert(task !== "coordinator");
  return client.actorWorker(role(task), null, { leaseMs }).register("message", async (ctx, input) => {
    const { attempt } = ctx;
    const job = work.parse(input);
    assert.equal(job.job, task);
    assert.equal(ctx.invocationId, assignment(ctx.key, task));
    await emit({ task, attempt, kind: "claimed", detail: "Claimed the " + task + " assignment", host });
    if (ctx.checkpointIndex === 2) {
      const result = receipt.parse(ctx.progress);
      await emit({ task, attempt, kind: "restored", host, digest: result.digest, detail: "Report already queued" });
      return result;
    }

    assert.equal(await hostId(placement.context), host, "Docker context changed");
    const store = artifacts(client, ctx.key);
    const inputs = await store.assemble(job.inputs);
    await using box = await startBox(placement);
    await emit({ task, attempt, host, kind: "sandbox", detail: "Isolated " + placement.storage + " workspace" });
    if (!ctx.checkpointIndex) {
      await box.write(inputs);
      const files = await box.read();
      assert.deepEqual(files, inputs);
      await emit({ task, attempt, host, kind: "executing",
        detail: task === "test" ? "Running node --test quote.test.mjs" :
          mode === "model" ? "Requesting a structured model decision" : "Applying offline rules" });
      const produced = task === "test"
        ? { "results.txt": await box.runTests() }
        : await generate(task, files, mode, ctx.signal);
      await box.write(produced);
      const value = await box.read();
      assert.deepEqual(value, { ...inputs, ...produced });
      const item = { job: task, content: value[output[task]]! };
      await ctx.checkpoint({ item, host });
      await emit({ task, attempt, host, kind: "generated", digest: identify(item).digest,
        detail: "Checkpointed " + output[task] + (task === "test" ? " after running the project tests" : " via " + mode) });
    } else {
      const { item, host: original } = saved.parse(ctx.progress);
      const files = { ...inputs, [output[task]]: item.content };
      const existing = await box.read();
      // A second replacement on the new host can find files the first one restored.
      const local = placement.storage === "volume" && (original === host || Object.keys(existing).length > 0);
      assert.deepEqual(existing, local ? files : {});
      if (!local) {
        await box.write(files);
        assert.deepEqual(await box.read(), files);
      }
      await emit({ task, attempt, host, kind: "restored", digest: identify(item).digest,
        detail: local ? "Verified the retained volume" : "Rebuilt an empty workspace from the checkpoint" });
    }
    const { item } = saved.parse(ctx.progress);
    assert.equal(item.job, task);
    const result = await store.publish(item);
    await emit({ task, attempt, host, kind: "published", digest: result.digest,
      detail: "Received publication receipt for " + output[task] });
    await ctx.checkpoint(result, { messages: [{
      messageId: report(ctx.key, task), targetName: role("coordinator"), targetKey: ctx.key, payload: result,
    }] });
    await emit({ task, attempt, host, kind: "reported", digest: result.digest, detail: "Queued the " + task + " report" });
    return result;
  });
}

async function run(config: Settings, signal: AbortSignal) {
  const client = await Client.connect(config.connection);
  try {
    const actor = config.task === "coordinator" ? coordinator(client) : worker(client, config);
    for (;;) {
      const settled = await actor.runOnce(signal);
      if (!settled) {
        await delay(100, undefined, { signal });
        continue;
      }
      if (settled.status !== "succeeded") {
        await emit({ task: config.task, invocationId: settled.invocationId, attempt: settled.attempt, kind: "failed",
          detail: "The " + config.task + " turn returned " + settled.status + ". Check the preceding operation." });
        throw new Error("Turn did not complete");
      }
      const done = config.task !== "coordinator" || settled.result === true;
      await emit({
        task: config.task, invocationId: settled.invocationId, attempt: settled.attempt, kind: done ? "completed" : "reported",
        detail: "Settled " + settled.invocationId.replace(settled.key + "-", ""),
      });
      if (done) return;
    }
  } finally {
    await client.close();
  }
}

const disconnected = () => process.exit(1);
process.once("disconnect", disconnected);
try {
  const config = settings.parse((await once(process, "message"))[0]);
  const stop = new AbortController();
  process.once("SIGTERM", () => stop.abort());
  await run(config, stop.signal);
} finally {
  process.off("disconnect", disconnected);
  process.disconnect();
}
