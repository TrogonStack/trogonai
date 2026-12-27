import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import {
  ActorClient, ActorConflictError, ActorTerminalError, ActorWorker, Client, LocalClock, LocalNetwork,
  ActorSuspended, ObjectHandle, ObjectTurnBusyError, ObjectTurnLostError, PayloadTooLargeError, object,
  AuthenticationFailed, PayloadProtection, ProtectedCodec,
  type ActorContext, type ActorRecord, type ObjectTurnResponseData,
} from "../src/index.js";

const counter = object({
  name: "counter", initialState: 0,
  handlers: { add(ctx, n: number) { return ctx.state += n; } },
  views: { read(ctx) { return ctx.state; } },
});

function actorCodecs() {
  const key = (value: number) => new Uint8Array(32).fill(value);
  const oldProtection = new PayloadProtection({
    origins: { actors: { current: "k1", keys: {
      k1: { encryptionKey: key(1), fingerprintKey: key(2) },
    } } },
  });
  const oldCodec = new ProtectedCodec("actors", oldProtection);
  const rotatedProtection = new PayloadProtection({
    origins: { actors: { current: "k2", keys: {
      k1: { encryptionKey: key(1), fingerprintKey: key(2), readOnly: true },
      k2: { encryptionKey: key(3), fingerprintKey: key(4) },
    } } },
  });
  const rotatedCodec = new ProtectedCodec("actors", rotatedProtection);
  return { oldCodec, rotatedCodec };
}

describe("durable actor inbox", () => {
  it("binds protected state to distinct actor names and keys across SDKs", async () => {
    const vectors: Array<{ name: string; key: string; stateId: string; wrongId: string }> = JSON.parse(
      readFileSync(new URL("../../../conformance/actor_state_ids.json", import.meta.url), "utf8"),
    );
    const { oldCodec, rotatedCodec } = actorCodecs();
    for (const { name, key, stateId, wrongId } of vectors) {
      const network = new LocalNetwork();
      const actor = new ActorClient(network, name, key, oldCodec);
      const worker = new ActorWorker(network, name, 0, {}, oldCodec)
        .register("add", (ctx, input: number) => ctx.state += input);
      await actor.submit("add", 2, { invocationId: "one" });
      expect(await worker.runOnce()).toMatchObject({ result: 2 });
      await actor.submit("add", 3, { invocationId: "two" });
      const { data } = await network.send<unknown, ActorRecord>({
        kind: "object.invoke", head: { version: "", corrId: "" },
        data: { name, action: "claim", method: "add", leaseMs: 1000 },
      });
      expect(await rotatedCodec.decodeAsync(data.state!, { promiseId: stateId, field: "value" })).toBe(2);
      await expect(rotatedCodec.decodeAsync(data.state!, { promiseId: wrongId, field: "value" }))
        .rejects.toThrow(AuthenticationFailed);
      await network.close();
    }
  });

  it("protects actor payloads and reads retained state after key rotation", async () => {
    const network = new LocalNetwork();
    const { oldCodec, rotatedCodec } = actorCodecs();
    const writes = vi.spyOn(oldCodec, "encodeAsync");
    const first = new ActorClient(network, "counter", "a", oldCodec);
    const worker = new ActorWorker(network, "counter", 0, {}, oldCodec)
      .register("add", async (ctx, input: number) => {
        ctx.state += input;
        await ctx.checkpoint({ progress: input });
        return ctx.state;
      });
    await first.submit("add", 2, { invocationId: "one" });
    expect(await worker.runOnce()).toMatchObject({ result: 2, progress: { progress: 2 } });

    expect(writes).toHaveBeenCalledWith(2, { promiseId: "actor/counter/a", field: "value" });
    const ordinary = new ObjectHandle(network, counter, "a");
    await expect(ordinary.view("read")).rejects.toMatchObject({ status: 409 });
    await expect(ordinary.callExclusive("add", 10)).rejects.toMatchObject({ status: 409 });
    const rotated = new ActorClient(network, "counter", "a", rotatedCodec);
    expect(await rotated.get("one")).toMatchObject({ result: 2, progress: { progress: 2 } });
    await rotated.submit("add", 3, { invocationId: "two" });
    const rotatedWorker = new ActorWorker(network, "counter", 0, {}, rotatedCodec)
      .register("add", (ctx, input: number) => ctx.state + input);
    expect(await rotatedWorker.runOnce()).toMatchObject({ result: 5 });
    await network.close();
  });

  it("recovers protected submissions and sends across rotation without accepting changed arguments", async () => {
    const network = new LocalNetwork();
    const { oldCodec, rotatedCodec } = actorCodecs();
    const sender = new ActorClient(network, "sender", "a", oldCodec);
    const replacement = new ActorClient(network, "sender", "a", rotatedCodec);
    const options = { invocationId: "job" };
    const first = await sender.submit("run", { z: 1, a: null }, options);
    expect(await replacement.submit("run", { a: null, z: 1 }, options)).toEqual(first);
    await expect(replacement.submit("run", { z: 2 }, options)).rejects.toThrow(ActorConflictError);
    await expect(replacement.submit("other", first.input, options)).rejects.toThrow(ActorConflictError);
    await expect(replacement.submit("run", first.input, { ...options, maxAttempts: 2 })).rejects.toThrow(ActorConflictError);

    const message = { messageId: "m1", targetName: "receiver", targetKey: "b", payload: null };
    await sender.send("job", message);
    await replacement.send("job", message);
    await expect(replacement.send("job", { ...message, payload: false })).rejects.toMatchObject({ status: 409 });
    await expect(replacement.send("job", { ...message, targetKey: "other" })).rejects.toMatchObject({ status: 409 });
    const other = new ActorClient(network, "sender", "other", rotatedCodec);
    await other.submit("run", null, options);
    await expect(other.send("job", message)).rejects.toMatchObject({ status: 409 });
    await other.cancel("job");

    const handlerMessage = { ...message, messageId: "m2", payload: 2 };
    const worker = new ActorWorker(network, "sender", 0, {}, oldCodec)
      .register("run", async ctx => {
        await ctx.send(handlerMessage);
        throw new Error("restart");
      });
    expect(await worker.runOnce()).toMatchObject({ status: "queued" });
    await sender.steer("job", false, { instructionId: "i1" });
    const next = new ActorWorker(network, "sender", 0, {}, rotatedCodec)
      .register("run", async ctx => {
        await ctx.send(handlerMessage);
        const instructions = await ctx.readSteering();
        const fresh = { ...message, messageId: "m3", payload: 3 };
        await ctx.checkpoint("sent", { messages: [message, fresh, { ...fresh }] });
        return instructions.map(item => item.instruction);
      });
    expect(await next.runOnce()).toMatchObject({ status: "succeeded", progress: "sent", result: [false] });
    const receiver = new ActorWorker(network, "receiver", 0, {}, rotatedCodec)
      .register("message", (_, value) => value);
    for (const [invocationId, result] of [["m1", null], ["m2", 2], ["m3", 3]]) {
      expect(await receiver.runOnce()).toMatchObject({ invocationId, result, status: "succeeded" });
    }
    expect(await receiver.runOnce()).toBeUndefined();
    await network.close();
  });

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

  it("preserves legacy JSON key order on clear message retries", async () => {
    const network = new LocalNetwork();
    try {
      const sender = new ActorClient(network, "counter", "a");
      await sender.submit("run", null, { invocationId: "job" });
      const target = { messageId: "m1", targetName: "receiver", targetKey: "b" };
      // The earlier SDK persisted {"z":1,"a":2} in insertion order.
      await network.send({
        kind: "object.invoke", head: { corrId: "", version: "" },
        data: {
          name: "counter", key: "a", invocationId: "job", action: "send",
          ...target, payload: { data: "eyJ6IjoxLCJhIjoyfQ" },
        },
      });
      const message = { ...target, payload: { z: 1, a: 2 } };
      await sender.send("job", message);
      await expect(sender.send("job", { ...target, payload: { z: 1, a: 3 } }))
        .rejects.toMatchObject({ status: 409 });

      const worker = new ActorWorker(network, "counter", 0).register("run", async ctx => {
        await ctx.send(message);
        await ctx.checkpoint("sent", { messages: [message] });
        return null;
      });
      expect(await worker.runOnce()).toMatchObject({ status: "succeeded" });
      const receiver = new ActorWorker(network, "receiver", 0).register("message", (_, value) => value);
      expect(await receiver.runOnce()).toMatchObject({ result: message.payload });
      expect(await receiver.runOnce()).toBeUndefined();
    } finally {
      await network.close();
    }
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

describe("actor coordination", () => {
  it("recovers a child dispatched before the caller loses its lease and reports a terminal failure", async () => {
    const clock = new LocalClock(1000);
    const network = new LocalNetwork({ clock });
    const actor = new ActorClient(network, "assistant", "alice");
    const service = new ActorClient(network, "refund", "order");
    const stop = new AbortController();
    try {
      const parent = new ActorWorker(network, "assistant", 0, { leaseMs: 1000 }).register("chat", async ctx => {
        const child = await ctx.callActor({
          targetName: "refund", targetKey: "order", childInvocationId: "payment", method: "pay", input: 7,
        });
        if (ctx.attempt === 1) stop.abort();
        return (await ctx.waitForChild(child)).status;
      });
      await actor.submit("chat", null, { invocationId: "parent", maxAttempts: 2 });
      await expect(parent.runOnce(stop.signal)).rejects.toMatchObject({ name: "AbortError" });
      await clock.advanceBy(1000);
      expect(await parent.runOnce()).toMatchObject({ status: "suspended", attempt: 2 });
      expect((await service.inspect()).entries).toHaveLength(1);
      const child = new ActorWorker(network, "refund", 0).register("pay", () => { throw new ActorTerminalError(); });
      expect(await child.runOnce()).toMatchObject({ status: "failed" });
      expect(await parent.runOnce()).toMatchObject({ status: "succeeded", result: "failed", attempt: 2 });
    } finally {
      await network.close();
    }
  });

  it("rejects dependencies on a blocked FIFO head and wakes a parent after child cancellation", async () => {
    const client = Client.local();
    try {
      const a = client.actor("assistant", "a");
      const b = client.actor("assistant", "b");
      const first = await a.submit("chat", null, { invocationId: "first" });
      const behind = await a.submit("chat", null, { invocationId: "behind" });
      const child = await b.submit("chat", null, { invocationId: "child" });
      const worker = client.actorWorker("assistant", 0).register("chat", async ctx => {
        if (ctx.key === "a") return (await ctx.waitForChild(child)).status;
        for (const blocked of [child, first, behind]) {
          await expect(ctx.waitForChild(blocked)).rejects.toMatchObject({ status: 409, message: "child_cycle" });
        }
        return ctx.suspend("approval");
      });
      expect(await worker.runOnce()).toMatchObject({ status: "suspended", child: { invocationId: "child" } });
      expect(await worker.runOnce()).toMatchObject({ status: "suspended", waitId: "approval" });
      expect((await b.inspect()).entries[0]).toMatchObject({ waitId: "approval" });
      await b.cancel("child");
      expect(await worker.runOnce()).toMatchObject({ result: "cancelled", invocationId: "first" });
    } finally {
      await client.close();
    }
  });

  it("requires a read on the owning lease before acknowledging instructions", async () => {
    const clock = new LocalClock(1000);
    const network = new LocalNetwork({ clock });
    const actor = new ActorClient(network, "assistant", "a");
    const address = { name: "assistant", key: "a", invocationId: "first" };
    const send = async (data: object) => (await network.send<unknown, ActorRecord>({
      kind: "object.invoke", head: { corrId: "", version: "" }, data,
    })).data;
    const claim = () => send({ name: "assistant", action: "claim", method: "chat", leaseMs: 1000 });
    try {
      await actor.submit("chat", null, { invocationId: "first" });
      await actor.steer("first", "review", { instructionId: "one" });
      const first = await claim();
      await send({ ...address, action: "readsteering", turnToken: first.turnToken });
      await clock.advanceBy(1000);
      const next = await claim();
      await expect(send({ ...address, action: "readsteering", turnToken: first.turnToken }))
        .rejects.toMatchObject({ status: 409, message: "turn_lost" });
      const completion = {
        ...address, action: "complete", turnToken: next.turnToken, checkpointIndex: 0, state: next.input, result: next.input,
      };
      await expect(send(completion)).rejects.toMatchObject({ status: 409, message: "steering_pending" });
      await expect(send({ ...completion, ackSteeringThrough: 1 })).rejects.toMatchObject({ status: 409, message: "invalid_ack" });
      expect((await actor.inspect()).entries[0]).toMatchObject({ status: "running", pendingInstructions: 1 });
      await send({ ...address, action: "readsteering", turnToken: next.turnToken });
      expect(await send({ ...completion, ackSteeringThrough: 1 })).toMatchObject({ status: "succeeded" });
      expect((await actor.inspect()).entries[0]).toMatchObject({ pendingInstructions: 0 });
    } finally {
      await network.close();
    }
  });

  it("keeps steering when a checkpoint's outgoing messages conflict", async () => {
    const clock = new LocalClock(1000);
    const network = new LocalNetwork({ clock });
    const actor = new ActorClient(network, "assistant", "a");
    try {
      await actor.submit("chat", null, { invocationId: "first" });
      await actor.steer("first", { type: "review", order: 7 }, { instructionId: "one" });
      await actor.steer("first", { order: 7, type: "review" }, { instructionId: "one" });
      const message = { messageId: "notice", targetName: "sink", targetKey: "b" };
      const worker = new ActorWorker(network, "assistant", 0, { leaseMs: 1000 }).register("chat", async ctx => {
        const batch = await ctx.readSteering();
        if (ctx.attempt === 1) {
          await ctx.checkpoint("invalid", {
            messages: [{ ...message, payload: "first" }, { ...message, payload: "different" }],
          });
        }
        return batch;
      });
      await expect(worker.runOnce()).rejects.toMatchObject({ status: 409, message: "message_conflict" });
      expect((await actor.inspect()).entries[0]).toMatchObject({ pendingInstructions: 1, checkpointIndex: 0 });
      expect((await new ActorClient(network, "sink", "b").inspect()).entries).toEqual([]);
      await clock.advanceBy(1000);
      expect(await worker.runOnce()).toMatchObject({ result: [{ instructionId: "one", instruction: { type: "review", order: 7 } }] });
    } finally {
      await network.close();
    }
  });

  it("rejects unbounded inspection and pages carrying payloads or another key", async () => {
    const network = new LocalNetwork();
    const actor = new ActorClient(network, "assistant", "a");
    try {
      await expect(actor.inspect({ limit: 101 })).rejects.toThrow(RangeError);
      await expect(actor.inspect({ afterSequence: -1 })).rejects.toThrow(RangeError);
      await actor.submit("chat", null, { invocationId: "first" });
      const page = await actor.inspect();
      const reply = { kind: "object.invoke", head: { corrId: "", version: "", status: 200 } };
      vi.spyOn(network, "send")
        .mockResolvedValueOnce({ ...reply, data: {
          ...page, status: "inspected", entries: [{ ...page.entries[0], input: "private" }],
        } })
        .mockResolvedValueOnce({ ...reply, data: { ...page, key: "other", status: "inspected" } });
      await expect(actor.inspect()).rejects.toThrow("Invalid actor response");
      await expect(actor.inspect()).rejects.toThrow("Unexpected actor inspection");
    } finally {
      await network.close();
    }
  });

  it("holds the parent's FIFO position until its child finishes and preserves the attempt", async () => {
    const client = Client.local();
    try {
      const actor = client.actor("assistant", "alice");
      const child = { name: "refund", key: "order", invocationId: "payment" };
      await actor.submit("chat", "private", { invocationId: "parent", maxAttempts: 1 });
      await actor.submit("chat", null, { invocationId: "later" });
      const parent = client.actorWorker("assistant", 0).register("chat", async ctx => {
        if (ctx.invocationId === "later") return "later";
        if (!ctx.checkpointIndex) await ctx.checkpoint("requested");
        const call = await ctx.callActor({
          targetName: child.name, targetKey: child.key, method: "pay", input: 7,
          childInvocationId: child.invocationId,
        });
        return (await ctx.waitForChild(call)).result;
      });
      expect(await parent.runOnce()).toMatchObject({ status: "suspended", child });
      await expect(actor.resume("parent", { waitId: "payment" })).rejects.toMatchObject({ status: 409 });
      expect(await parent.runOnce()).toBeUndefined();
      const page = await actor.inspect({ limit: 1 });
      expect(page.entries).toEqual([{
        invocationId: "parent", sequence: 1, method: "chat", attempt: 1, maxAttempts: 1,
        checkpointIndex: 1, status: "suspended", child, pendingInstructions: 0, leaseExpirations: 0,
      }]);
      expect(page.nextSequence).toBe(1);
      expect(await actor.inspect({ afterSequence: page.nextSequence! })).toMatchObject({
        entries: [{ invocationId: "later", sequence: 2, status: "queued" }],
      });
      const payment = client.actorWorker("refund", 0).register("pay", (_ctx, input) => input);
      expect(await payment.runOnce()).toMatchObject({ status: "succeeded" });
      expect(await actor.get("parent")).toMatchObject({ status: "queued", attempt: 1 });
      expect(await parent.runOnce()).toMatchObject({ status: "succeeded", result: 7, attempt: 1 });
      expect(await parent.runOnce()).toMatchObject({ invocationId: "later", result: "later" });
      expect(await payment.runOnce()).toBeUndefined();
    } finally {
      await client.close();
    }
  });

  it("returns an already settled child and never revives a cancelled parent", async () => {
    const client = Client.local();
    try {
      const actor = client.actor("assistant", "alice");
      const service = client.actor("refund", "order");
      const child = await service.submit("pay", null, { invocationId: "early" });
      const payment = client.actorWorker("refund", 0).register("pay", () => "done");
      await payment.runOnce();
      await actor.submit("chat", null, { invocationId: "first" });
      const parent = client.actorWorker("assistant", 0).register("chat", async ctx => {
        const id = ctx.invocationId === "first" ? child.invocationId : "late";
        return (await ctx.waitForChild({ ...child, invocationId: id })).result;
      });
      expect(await parent.runOnce()).toMatchObject({ result: "done", attempt: 1 });
      await service.submit("pay", null, { invocationId: "late" });
      await actor.submit("chat", null, { invocationId: "second" });
      expect(await parent.runOnce()).toMatchObject({ status: "suspended" });
      await actor.cancel("second");
      expect(await payment.runOnce()).toMatchObject({ status: "succeeded" });
      expect(await parent.runOnce()).toBeUndefined();
      expect((await actor.inspect()).entries[1]).toMatchObject({ status: "cancelled" });
      expect(await actor.get("second")).not.toHaveProperty("child");
    } finally {
      await client.close();
    }
  });

  it("redelivers ordered steering after lease loss and acknowledges only what was read at checkpoint", async () => {
    const clock = new LocalClock(1000);
    const network = new LocalNetwork({ clock });
    const actor = new ActorClient(network, "assistant", "alice");
    const steer = (instructionId: string, value: unknown) => actor.steer("first", value, { instructionId });
    const seen: unknown[] = [];
    try {
      await actor.submit("chat", null, { invocationId: "first" });
      await actor.submit("chat", null, { invocationId: "second" });
      const worker = new ActorWorker(network, "assistant", 0, { leaseMs: 1000 }).register("chat", async ctx => {
        if (ctx.invocationId === "second") return 0;
        if (ctx.attempt === 1) {
          await steer("one", "review");
          await ctx.steer("hold", { instructionId: "two" });
          await steer("one", "review");
          seen.push(await ctx.readSteering(), await ctx.readSteering());
          await clock.advanceBy(1000);
          await ctx.checkpoint("lost");
        }
        seen.push(await ctx.readSteering());
        await steer("three", null);
        await ctx.checkpoint("saved");
        seen.push(await ctx.readSteering());
        return 1;
      });
      await expect(worker.runOnce()).rejects.toThrow(ObjectTurnLostError);
      expect((await actor.inspect()).entries).toMatchObject([
        { status: "queued", leaseExpirations: 1, attempt: 1, pendingInstructions: 2, checkpointIndex: 0 },
        { status: "queued", attempt: 0, pendingInstructions: 0 },
      ]);
      await expect(steer("one", "different")).rejects.toMatchObject({ status: 409, message: "instruction_conflict" });
      expect(await worker.runOnce()).toMatchObject({ status: "succeeded", attempt: 2, result: 1 });
      const first = [
        { sequence: 1, instructionId: "one", instruction: "review" },
        { sequence: 2, instructionId: "two", instruction: "hold" },
      ];
      expect(seen).toEqual([first, [], first, [{ sequence: 3, instructionId: "three", instruction: null }]]);
      expect((await actor.inspect()).entries[0]).toMatchObject({ pendingInstructions: 0, checkpointIndex: 1 });
      expect(await steer("one", "review")).toMatchObject({ status: "succeeded" });
      expect(await worker.runOnce()).toMatchObject({ invocationId: "second" });
    } finally {
      await network.close();
    }
  });

  it("requeues a late instruction on the same attempt without committing the interrupted result", async () => {
    const client = Client.local();
    try {
      const actor = client.actor("assistant", "alice");
      await actor.submit("chat", null, { invocationId: "first", maxAttempts: 1 });
      const worker = client.actorWorker("assistant", 0).register("chat", async ctx => {
        const instructions = await ctx.readSteering();
        if (!instructions.length) {
          await actor.steer("first", "correct", { instructionId: "late" });
          ctx.state = 100;
          return "discard";
        }
        return [ctx.state, instructions[0]!.instruction];
      });
      const interrupted = await worker.runOnce();
      expect(interrupted).toMatchObject({ status: "queued", attempt: 1 });
      expect(interrupted).not.toHaveProperty("result");
      expect(await worker.runOnce()).toMatchObject({ result: [0, "correct"], attempt: 1 });
    } finally {
      await client.close();
    }
  });
});
