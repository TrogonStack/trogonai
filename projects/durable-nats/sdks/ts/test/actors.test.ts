import { describe, expect, it, vi } from "vitest";
import {
  ActorClient, ActorConflictError, ActorTerminalError, ActorWorker, Client, LocalClock, LocalNetwork,
  ActorSuspended, ObjectHandle, ObjectTurnBusyError, ObjectTurnLostError, PayloadTooLargeError, object,
  type ActorContext, type ActorRecord, type ObjectTurnResponseData,
} from "../src/index.js";

const counter = object({
  name: "counter", initialState: 0,
  handlers: { add(ctx, n: number) { return ctx.state += n; } },
  views: { read(ctx) { return ctx.state; } },
});

describe("durable actor inbox", () => {
  it("retains matching calls and results while conflicting requests and unknown handlers cannot run", async () => {
    const client = Client.local();
    const actor = client.actor("counter", "a");
    const options = { invocationId: "one" };
    const first = await actor.submit("add", { b: 1, a: null }, options);
    expect(first).toMatchObject({ sequence: 1, attempt: 0, status: "queued", checkpointIndex: 0 });
    expect(await actor.submit("add", { a: null, b: 1 }, options)).toEqual(first);
    await expect(actor.submit("add", 2, options)).rejects.toThrow(ActorConflictError);
    await expect(actor.submit("add", first.input, { ...options, maxAttempts: 1 })).rejects.toThrow(ActorConflictError);
    await expect(actor.get("missing")).rejects.toMatchObject({ status: 404 });
    await expect(actor.submit("add", null, { ...options, maxAttempts: 101 })).rejects.toThrow(RangeError);
    await expect(actor.submit("add", { bad: NaN }, options)).rejects.toThrow(TypeError);
    await actor.submit("other", null, { invocationId: "two" });
    const worker = client.actorWorker("counter", 0).register("other", () => 1);
    expect(await worker.runOnce()).toBeUndefined();
    worker.register("add", async (ctx, input: { b: number }) => {
      ctx.state += input.b;
      await ctx.checkpoint(null);
      return null;
    });
    const done = await worker.runOnce();
    expect(done).toMatchObject({ result: null, progress: null, checkpointIndex: 1, status: "succeeded" });
    expect(await actor.cancel("one")).toEqual(done);
    expect(await actor.submit("add", first.input, options)).toEqual(done);
    expect(await worker.runOnce()).toMatchObject({ sequence: 2, result: 1 });
    expect(await client.object(counter, "a").view("read")).toBe(1);
    await client.close();
  });

  it("holds a checkpoint for the replacement and fences stale completion after expiry", async () => {
    const clock = new LocalClock(1000);
    const network = new LocalNetwork({ clock });
    const actor = new ActorClient(network, "counter", "a");
    await actor.submit("add", 3, { invocationId: "a" });
    await actor.submit("add", 4, { invocationId: "b" });
    let release!: () => void;
    let ready!: () => void;
    const hold = new Promise<void>(resolve => { release = resolve; });
    const entered = new Promise<void>(resolve => { ready = resolve; });
    const worker = new ActorWorker(network, "counter", 0, { leaseMs: 1000 });
    worker.register("add", async (ctx, input: number) => {
      if (!ctx.checkpointIndex) {
        ctx.state += input;
        await ctx.checkpoint(3);
      } else {
        expect(ctx.progress).toBe(3);
      }
      if (ctx.invocationId === "a" && ctx.attempt === 1) {
        ready();
        await hold;
        ctx.state = 99;
      }
      return ctx.state;
    });
    const stalled = worker.runOnce();
    await Promise.race([entered, stalled]);
    const view = new ObjectHandle(network, counter, "a");
    expect(await view.view("read")).toBe(3);
    await expect(view.call("add", 1)).rejects.toThrow(ObjectTurnBusyError);
    expect(await worker.runOnce()).toBeUndefined();
    await new ActorClient(network, "counter", "other").submit("add", 6, { invocationId: "other" });
    expect(await worker.runOnce()).toMatchObject({ key: "other", result: 6 });
    await clock.advanceBy(1000);
    expect(await worker.runOnce()).toMatchObject({ invocationId: "a", attempt: 2, result: 3 });
    release();
    await expect(stalled).rejects.toThrow(ObjectTurnLostError);
    expect(await worker.runOnce()).toMatchObject({ invocationId: "b", attempt: 1, result: 7 });
    expect(await view.view("read")).toBe(7);
    await network.close();
  });

  it("keeps earlier live waiters ahead of submissions and later waiters behind them", async () => {
    const network = new LocalNetwork();
    const actor = new ActorClient(network, "counter", "a");
    const turn = async (action: string, fields: object) => (await network.send<unknown, ObjectTurnResponseData>({
      kind: "object.turn", head: { version: "", corrId: "" },
      data: { name: "counter", key: "a", action, ...fields },
    })).data;
    const { turnToken } = await turn("acquire", { leaseMs: 10000 });
    const early = { waiterId: "early", leaseMs: 10000 };
    const late = { ...early, waiterId: "late" };
    await turn("enqueue", early);
    await actor.submit("add", 2, { invocationId: "one" });
    await turn("enqueue", late);
    await turn("release", { turnToken });
    const worker = new ActorWorker(network, "counter", 0).register("add", () => 2);
    expect(await worker.runOnce()).toBeUndefined();
    const grant = await turn("poll", early);
    await turn("release", { turnToken: grant.turnToken });
    expect(await turn("poll", late)).toEqual({ granted: false, position: 1 });
    expect(await worker.runOnce()).toMatchObject({ result: 2 });
    expect(await turn("poll", late)).toMatchObject({ granted: true });
    await network.close();
  });

  it("caps retries, honours terminal errors and fences cancellation without rolling back checkpoints", async () => {
    const client = Client.local();
    const actor = client.actor("counter", "a");
    for (const invocationId of ["retry", "terminal", "cancel", "skip", "last"]) {
      await actor.submit("add", null, { invocationId, maxAttempts: 2 });
    }
    const worker = client.actorWorker("counter", 0).register("add", async ctx => {
      ctx.state++;
      if (ctx.invocationId === "retry") throw new Error("transient");
      if (ctx.invocationId === "terminal") throw new ActorTerminalError();
      if (ctx.invocationId === "cancel") {
        await ctx.checkpoint(1);
        await actor.cancel(ctx.invocationId);
        ctx.state++;
      }
      return ctx.state;
    });
    expect(await actor.cancel("skip")).toMatchObject({ status: "cancelled", attempt: 0 });
    expect(await worker.runOnce()).toMatchObject({ status: "queued", attempt: 1 });
    expect(await worker.runOnce()).toMatchObject({ status: "failed", attempt: 2 });
    expect(await worker.runOnce()).toMatchObject({ status: "failed", attempt: 1 });
    await expect(worker.runOnce()).rejects.toThrow(ObjectTurnLostError);
    expect(await actor.get("cancel")).toMatchObject({ status: "cancelled", progress: 1 });
    expect(await worker.runOnce()).toMatchObject({ invocationId: "last", result: 2 });
    await client.close();
  });

  it("never writes a failure after an ambiguous completion or from a retained callback", async () => {
    const network = new LocalNetwork();
    const actor = new ActorClient(network, "counter", "a");
    await actor.submit("add", 3, { invocationId: "a" });
    const send = network.send.bind(network);
    const actions: string[] = [];
    vi.spyOn(network, "send").mockImplementation(async env => {
      const action = (env.data as ActorRecord & { action: string }).action;
      actions.push(action);
      const result = await send(env);
      if (action === "complete") throw new Error("reply lost");
      return result;
    });
    let saved!: ActorContext<number>;
    const worker = new ActorWorker(network, "counter", 0).register("add", ctx => {
      saved = ctx;
      return ++ctx.state;
    });
    await expect(worker.runOnce()).rejects.toThrow("reply lost");
    await expect(saved.checkpoint(2)).rejects.toThrow(ObjectTurnLostError);
    expect(await actor.get("a")).toMatchObject({ status: "succeeded", result: 1 });
    expect(actions).toEqual(["claim", "complete", "get"]);
    await network.close();
  });

  it("continues serving after cancellation and stops its idle loop on abort", async () => {
    const client = Client.local();
    const actor = client.actor("counter", "a");
    await actor.submit("add", null, { invocationId: "first" });
    await actor.submit("add", null, { invocationId: "second" });
    const worker = client.actorWorker("counter", 0, { pollMs: 5 }).register("add", async ctx => {
      if (ctx.invocationId === "first") await actor.cancel(ctx.invocationId);
      return ++ctx.state;
    });
    const stop = new AbortController();
    const serving = worker.run(stop.signal);
    try {
      await vi.waitFor(async () => expect(await actor.get("second")).toMatchObject({ status: "succeeded", result: 1 }));
    } finally {
      stop.abort();
      await serving;
      await client.close();
    }
  });

  it("rejects unexpected fields and malformed claims before calling a handler", async () => {
    const network = new LocalNetwork();
    const actor = new ActorClient(network, "counter", "a");
    await actor.submit("add", null, { invocationId: "first" });
    await expect(network.send({
      kind: "object.invoke", head: { corrId: "", version: "" },
      data: { name: "counter", key: "a", invocationId: "first", action: "cancel", turnToken: "unexpected" },
    })).rejects.toMatchObject({ status: 400 });
    const handler = vi.fn();
    const worker = new ActorWorker(network, "counter", 0).register("add", handler);
    const record = await actor.get("first");
    vi.spyOn(network, "send").mockResolvedValue({
      kind: "object.invoke", head: { corrId: "", version: "", status: 200 },
      data: { ...record, status: "running", turnToken: "invalid", input: { data: "bnVsbA" } },
    });
    await expect(worker.runOnce()).rejects.toThrow("Invalid actor response");
    expect(handler).not.toHaveBeenCalled();
    await network.close();
  });

  it("rejects oversized submissions and checkpoints without mutating local storage", async () => {
    const network = new LocalNetwork({ payloadLimitBytes: 1500 });
    const actor = new ActorClient(network, "counter", "a");
    const options = { invocationId: "one" };
    const big = "x".repeat(3000);
    await expect(actor.submit("add", big, options)).rejects.toThrow(PayloadTooLargeError);
    expect(await actor.submit("add", null, options)).toMatchObject({ sequence: 1 });
    const worker = new ActorWorker(network, "counter", 0).register("add", async ctx => {
      ctx.state = 1;
      await ctx.checkpoint(big);
      return ctx.state;
    });
    await expect(worker.runOnce()).rejects.toThrow(PayloadTooLargeError);
    expect(await actor.get("one")).toMatchObject({ checkpointIndex: 0 });
    expect(await new ObjectHandle(network, counter, "a").view("read")).toBe(0);
    await network.close();
  });

  it("suspends a turn, accepts steering, resumes, and records a send intent", async () => {
    const clock = new LocalClock(1000);
    const network = new LocalNetwork({ clock });
    const parent = new ActorClient(network, "counter", "a");
    await parent.submit("wait", 3, { invocationId: "parent", maxAttempts: 1 });
    await parent.submit("add", 4, { invocationId: "child" });
    const worker = new ActorWorker(network, "counter", 0)
      .register("wait", async ctx => {
        if (ctx.progress === undefined) {
          await ctx.checkpoint("waiting");
          await ctx.suspend("approval");
        }
        expect(ctx.steering).toEqual({ approved: true });
        expect(ctx.resumeValue).toEqual({ approved: true });
        return 3;
      })
      .register("add", (_ctx, value: number) => value);
    await expect(worker.runOnce()).resolves.toMatchObject({ status: "suspended", waitId: "approval" });
    await clock.advanceBy(86_400_000);
    expect(await worker.runOnce()).toBeUndefined();
    await parent.steer("parent", { approved: true });
    await expect(parent.resume("parent", { waitId: "approval", value: { approved: true } }))
      .resolves.toMatchObject({ status: "queued" });
    await expect(worker.runOnce()).resolves.toMatchObject({ status: "succeeded", result: 3, attempt: 1 });
    await expect(worker.runOnce()).resolves.toMatchObject({ status: "succeeded", result: 4 });
    await parent.submit("add", 1, { invocationId: "send-parent" });
    await expect(parent.send("send-parent", {
      messageId: "m1", targetName: "counter", targetKey: "b", payload: { ok: true },
    })).resolves.toMatchObject({ status: "queued" });
    await expect(parent.send("send-parent", {
      messageId: "m1", targetName: "counter", targetKey: "b", payload: { ok: true },
    })).resolves.toMatchObject({ status: "queued" });
    await expect(parent.send("send-parent", {
      messageId: "m1", targetName: "counter", targetKey: "b", payload: { ok: false },
    })).rejects.toMatchObject({ status: 409 });
    await network.close();
  });

  it("keeps local actor lifecycle semantics aligned with the server", async () => {
    const network = new LocalNetwork();
    const actor = new ActorClient(network, "counter", "a");
    await actor.submit("add", null, { invocationId: "wait" });

    await expect(network.send({
      kind: "object.invoke", head: { corrId: "", version: "" },
      data: { name: "counter", key: "a", invocationId: "wait", action: "resume", value: { data: "bnVsbA" } },
    })).rejects.toMatchObject({ status: 409, message: "not_suspended" });

    await expect(actor.suspend("wait", "approval")).resolves.toMatchObject({
      status: "suspended", waitId: "approval",
    });
    const conflict = { status: 409, message: "not_suspended" };
    await expect(actor.resume("wait", { waitId: "" })).rejects.toThrow(TypeError);
    // @ts-expect-error A legacy value cannot name the wait.
    await expect(actor.resume("wait", { approved: true })).rejects.toThrow(TypeError);
    await expect(network.send({
      kind: "object.invoke", head: { corrId: "", version: "" },
      data: { name: "counter", key: "a", invocationId: "wait", action: "resume" },
    })).rejects.toMatchObject(conflict);
    await expect(actor.resume("wait", { waitId: "wrong" })).rejects.toMatchObject(conflict);
    await expect(actor.resume("wait", { waitId: "approval" })).resolves.toMatchObject({ status: "queued" });
    await expect(actor.resume("wait", { waitId: "approval" })).rejects.toMatchObject(conflict);
    await actor.suspend("wait", "review");
    await expect(actor.resume("wait", { waitId: "approval" })).rejects.toMatchObject(conflict);
    expect(await actor.get("wait")).toMatchObject({ status: "suspended", waitId: "review" });
    const cancelled = await actor.cancel("wait");
    expect(cancelled.status).toBe("cancelled");
    expect(cancelled).not.toHaveProperty("waitId");
    await expect(actor.resume("wait", { waitId: "review" })).rejects.toMatchObject(conflict);
    await network.close();
  });

  it("retains an approval across a second external wait and a lost lease until checkpoint", async () => {
    const clock = new LocalClock(1000);
    const network = new LocalNetwork({ clock });
    const actor = new ActorClient(network, "counter", "a");
    await actor.submit("add", null, { invocationId: "one" });
    await actor.suspend("one", "approval");
    await actor.resume("one", { waitId: "approval", value: null });
    await actor.suspend("one", "maintenance");
    await expect(actor.resume("one", { waitId: "maintenance", value: false }))
      .rejects.toMatchObject({ status: 409, message: "resume_pending" });
    await actor.resume("one", { waitId: "maintenance" });
    expect(await actor.get("one")).not.toHaveProperty("resumeValue");

    const claim = () => network.send({
      kind: "object.invoke", head: { corrId: "", version: "" },
      data: { name: "counter", action: "claim", method: "add", leaseMs: 1000 },
    });
    expect((await claim()).data).toMatchObject({ attempt: 1, resumeValue: { data: "bnVsbA" } });
    await clock.advanceBy(1000);
    const next = (await claim()).data as ActorRecord;
    expect(next).toMatchObject({ attempt: 2, resumeValue: { data: "bnVsbA" } });
    await network.send({
      kind: "object.invoke", head: { corrId: "", version: "" },
      data: {
        name: "counter", key: "a", invocationId: "one", action: "checkpoint",
        turnToken: next.turnToken, checkpointIndex: 0, state: next.input, progress: next.input,
      },
    });
    await clock.advanceBy(1000);
    const afterCheckpoint = (await claim()).data;
    expect(afterCheckpoint).toMatchObject({ attempt: 3, checkpointIndex: 1 });
    expect(afterCheckpoint).not.toHaveProperty("resumeValue");
    await network.close();
  });

  it("dispatches local actor messages to recipient workers and deduplicates retries", async () => {
    const network = new LocalNetwork();
    const sender = new ActorClient(network, "sender", "source");
    const received: Array<[string, unknown]> = [];
    const receiver = new ActorWorker(network, "receiver", 0)
      .register("message", (ctx, value) => {
        received.push([ctx.invocationId, value]);
        return value;
      });
    const senderWorker = new ActorWorker(network, "sender", 0)
      .register("checkpoint", async ctx => {
        await ctx.checkpoint({ sent: true }, {
          messages: [{
            messageId: "message-1", targetName: "receiver", targetKey: "target", payload: { value: 7 },
          }],
        });
        return "checkpointed";
      });

    await sender.submit("checkpoint", null, { invocationId: "checkpoint" });
    expect(await senderWorker.runOnce()).toMatchObject({ status: "succeeded" });
    expect(await receiver.runOnce()).toMatchObject({ invocationId: "message-1", result: { value: 7 } });
    expect(received).toEqual([["message-1", { value: 7 }]]);

    senderWorker.register("retry", async ctx => {
      await ctx.send({
        messageId: "message-2", targetName: "receiver", targetKey: "target", payload: { value: 8 },
      });
      if (ctx.attempt === 1) throw new Error("retry");
      return "retried";
    });
    await sender.submit("retry", null, { invocationId: "retry" });
    expect(await senderWorker.runOnce()).toMatchObject({ status: "queued" });
    expect(await senderWorker.runOnce()).toMatchObject({ status: "succeeded" });
    expect(await receiver.runOnce()).toMatchObject({ invocationId: "message-2", result: { value: 8 } });
    expect(await receiver.runOnce()).toBeUndefined();
    expect(received).toEqual([
      ["message-1", { value: 7 }],
      ["message-2", { value: 8 }],
    ]);
    await network.close();
  });
  it("starts an actor-to-workflow call with a stable root ID", async () => {
    const client = Client.local({ group: "actor-workers" });
    const actor = client.actor("counter", "a");
    await expect(actor.startWorkflow({
      workflowId: "refund-1", functionName: "refund", args: [{ amount: 3 }],
    })).resolves.toEqual({ id: "refund-1" });
    await expect(actor.callWorkflow({
      workflowId: "refund-1", functionName: "refund", args: [{ amount: 3 }],
    })).resolves.toEqual({ id: "refund-1" });
    const workflow = await client.workflows.get("refund-1");
    expect(workflow.tags).toMatchObject({
      "workflow:fn": "refund", "workflow:target": "nats://workers.actor-workers",
    });
    await client.close();
  });
});
