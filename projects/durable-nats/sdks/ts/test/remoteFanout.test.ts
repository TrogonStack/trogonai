import { describe, expect, it, vi } from "vitest";
import {
  Future, FunctionRegistry, defaultCodec, isNotFound, replay, workerSubject, type Context, type RequestEnvelope,
} from "../src/index.js";
import { attempt, getPromise, settlePromise, SpyNetwork, type Workflow } from "./helpers/replayHarness.js";

function setup(workflow: Workflow, network = new SpyNetwork()) {
  const registry = new FunctionRegistry();
  registry.register("parent", workflow as (...args: unknown[]) => unknown);
  return { network, registry, run: () => attempt(network, registry, "parent", "parent") };
}

describe("durable futures", () => {
  it("dispatches all remote children before suspending and joins in requested order", async () => {
    const { network, registry, run } = setup(function* (ctx) {
      const remote = ctx.with({ group: "quote/branch", version: "v1" });
      const first = yield* remote.beginRpc<string>("quote", 1);
      const second = yield* remote.beginRpc<string>("quote", 2);
      return [yield* ctx.awaitFuture(first), yield* ctx.awaitFuture(second)];
    });
    expect(await run()).toEqual({ type: "suspended", awaiting: ["parent.0", "parent.1"] });
    for (const id of ["parent.0", "parent.1"]) {
      expect((await getPromise(network, id))?.tags).toMatchObject({
        "workflow:target": `nats://${workerSubject("quote/branch")}`,
        "workflow:fn-version": "v1",
        "workflow:parent": "parent",
        "workflow:fn": "quote",
      });
    }
    expect(await getPromise(network, "parent.0.0")).toBeUndefined();
    expect(await getPromise(network, "parent.2")).toBeUndefined();
    await settlePromise(network, "parent.1", "resolved", defaultCodec.encode("second"));
    expect(await run()).toEqual({ type: "suspended", awaiting: ["parent.0"] });
    await settlePromise(network, "parent.0", "resolved", defaultCodec.encode("first"));
    expect(await run()).toEqual({ type: "done", value: ["first", "second"] });
    const before = network.kinds.length;
    const report = await replay({ network, registry, rootId: "parent" });
    expect(report.calls.map((call) => call.kind)).toEqual(["rpc", "rpc"]);
    expect(new Set(network.kinds.slice(before))).toEqual(new Set(["promise.get"]));
  });

  it("joins a suspended local subtree without blocking the worker or adding a journal position", async () => {
    const { network, run } = setup(function* (ctx) {
      const future = yield* ctx.beginStep(function* local(child: Context) {
        return yield* child.with({ group: "child" }).rpc<number>("compute");
      });
      return [yield* ctx.awaitFuture(future), yield* ctx.awaitFuture(future)];
    });
    expect(await run()).toEqual({ type: "suspended", awaiting: ["parent.0.0"] });
    expect((await getPromise(network, "parent.0.0"))?.tags["workflow:target"]).toBe("nats://workers.child");
    await settlePromise(network, "parent.0.0", "resolved", defaultCodec.encode(9));
    expect(await run()).toEqual({ type: "done", value: [9, 9] });
    expect(await getPromise(network, "parent.1")).toBeUndefined();
  });

  it("reuses a settled local future without invoking its handler again", async () => {
    const invoke = vi.fn(async () => 42);
    const { run } = setup(function* (ctx) {
      const future = yield* ctx.beginStep(invoke);
      return yield* ctx.awaitFuture(future);
    });
    for (let i = 0; i < 2; i++) expect(await run()).toEqual({ type: "done", value: 42 });
    expect(invoke).toHaveBeenCalledOnce();
  });

  it("throws a local rejection at awaitFuture on first execution and at beginStep on replay", async () => {
    const invoke = vi.fn(async () => { throw new Error("denied"); });
    const { network, run } = setup(function* (ctx) {
      let future: Future<unknown>;
      try {
        future = yield* ctx.beginStep(invoke);
      } catch (error) {
        return { at: "beginStep", error };
      }
      try {
        return yield* ctx.awaitFuture(future);
      } catch (error) {
        return { at: "awaitFuture", error };
      }
    });
    expect(await run()).toMatchObject({ type: "done", value: { at: "awaitFuture", error: { message: "denied" } } });
    expect((await getPromise(network, "parent.0"))?.state).toBe("rejected");
    expect(await run()).toMatchObject({ type: "done", value: { at: "beginStep", error: { message: "denied" } } });
    expect(invoke).toHaveBeenCalledOnce();
  });

  it("throws a stored rejected remote outcome back at beginRpc", async () => {
    const { network, run } = setup(function* (ctx) {
      const future = yield* ctx.beginRpc("compute");
      try {
        return yield* ctx.awaitFuture(future);
      } catch (error) {
        return { handled: error };
      }
    });
    expect(await run()).toEqual({ type: "suspended", awaiting: ["parent.0"] });
    await settlePromise(network, "parent.0", "rejected", defaultCodec.encode("denied"));
    expect(await run()).toEqual({ type: "error", error: "denied" });
  });

  it("throws a stored rejected beginRpc outcome at the begin call", async () => {
    const { network, run } = setup(function* (ctx) {
      try {
        yield* ctx.beginRpc("compute");
        return "unexpected";
      } catch (error) {
        return { handled: error };
      }
    });
    expect(await run()).toEqual({ type: "suspended", awaiting: ["parent.0"] });
    await settlePromise(network, "parent.0", "rejected", defaultCodec.encode("denied"));
    expect(await run()).toEqual({ type: "done", value: { handled: "denied" } });
  });

  it("keeps unjoined remote work durable when returning", async () => {
    const { network, run } = setup(function* (ctx) {
      yield* ctx.beginRpc("compute");
      return "done";
    });
    expect(await run()).toEqual({ type: "suspended", awaiting: ["parent.0"] });
    await settlePromise(network, "parent.0", "resolved", defaultCodec.encode(1));
    expect(await run()).toEqual({ type: "done", value: "done" });
  });

  it("propagates an unjoined rejection that arrives before the parent returns", async () => {
    class RejectBeforeDispatchReturns extends SpyNetwork {
      override async send<D, R>(env: RequestEnvelope<D>) {
        const reply = await super.send<D, R>(env);
        if (env.kind === "promise.create" && (env.data as { id?: string }).id === "parent.0") {
          await settlePromise(this, "parent.0", "rejected", defaultCodec.encode("denied"));
        }
        return reply;
      }
    }

    const { network, run } = setup(function* (ctx) {
      yield* ctx.beginRpc("compute");
      return "done";
    }, new RejectBeforeDispatchReturns());
    expect(await run()).toEqual({ type: "suspended", awaiting: ["parent.0"] });
    expect((await getPromise(network, "parent.0"))?.state).toBe("rejected");
    expect(await run()).toEqual({ type: "error", error: "denied" });
    expect(network.created.filter((id) => id === "parent.0")).toHaveLength(1);
  });

  it("rejects a fabricated future even with the right child ID", async () => {
    const { run } = setup(function* (ctx) {
      const real = yield* ctx.beginStep(async () => 42);
      return yield* ctx.awaitFuture(new Future(real.id));
    });
    expect(await run()).toMatchObject({ type: "error", error: expect.any(TypeError) });
  });

  it("rejects an empty routing override before claiming a child", async () => {
    const { run } = setup(function* (ctx) {
      return yield* ctx.with({ group: " " }).rpc("compute");
    });
    expect(await run()).toMatchObject({ type: "error", error: expect.any(TypeError) });
  });

  it("exports the SDK's 404 classifier", () => {
    expect(isNotFound({ response: { head: { status: 404 } } })).toBe(true);
    expect(isNotFound({ status: 500 })).toBe(false);
  });
});
