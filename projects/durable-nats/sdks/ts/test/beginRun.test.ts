/**
 * beginRun.test.ts
 *
 * Tests ctx.beginRun() fan-out parallelism:
 *  - Multiple beginRun calls execute concurrently (flushed by the engine when
 *    the generator returns or suspends).
 *  - Each call returns a Future<T> with a deterministic child ID.
 *  - Child promises are created and settled in the network without blocking
 *    the generator between beginRun calls.
 *
 * Note: the generator is a *synchronous* generator (function*). Futures
 * cannot be awaited with `await` inside the generator body. The engine
 * flushes all in-flight futures via Promise.all when the generator returns.
 * To read a future's value inside the generator, use ctx.awaitFuture().
 *
 * Uses LocalNetwork; no Docker required.
 */

import { describe, it, expect } from "vitest";
import { LocalNetwork } from "../src/network.js";
import { FunctionRegistry } from "../src/registry.js";
import { defaultCodec } from "../src/codec.js";
import { runCoroutine, Future } from "../src/coroutine.js";
import type { Effect } from "../src/coroutine.js";
import type { Context } from "../src/context.js";

describe("ctx.beginRun (fan-out)", () => {
  it("returns a Future immediately without blocking", async () => {
    const network = new LocalNetwork();
    const registry = new FunctionRegistry();
    const parentId = "begin-run-1";

    await network.send({
      kind: "promise.create",
      head: { corrId: "", version: "" },
      data: {
        id: parentId,
        timeoutAt: Date.now() + 60_000,
        param: {},
        tags: {},
      },
    });

    const { Context } = await import("../src/context.js");
    const ctx = new Context({
      corrId: parentId,
      attempt: 0,
      network,
      codec: defaultCodec,
      pid: "test-pid",
      ttl: 30_000,
      group: "test",
      registry,
    });

    const receivedFutures: unknown[] = [];

    // beginRun fires child execution and immediately hands back a Future.
    // The generator continues without blocking. Futures are flushed (via
    // flushLocalWork) when the generator returns.
    function* parentFn(ctx: Context): Generator<Effect, string, unknown> {
      const fa: Future<number> = yield* ctx.beginRun(
        async (_c, x: unknown) => (x as number) * 10,
        3,
      );
      const fb: Future<number> = yield* ctx.beginRun(
        async (_c, x: unknown) => (x as number) * 10,
        7,
      );
      receivedFutures.push(fa, fb);
      // Generator returns immediately; engine flushes fa+fb concurrently.
      return "fan-out-started";
    }

    const gen = parentFn(ctx);
    const result = await runCoroutine(parentId, gen, {
      network,
      codec: defaultCodec,
      pid: "test-pid",
      ttl: 30_000,
      group: "test",
      registry,
      preload: [],
    });

    // Parent coroutine finishes (done). Engine flushed both children.
    expect(result.type).toBe("done");
    expect(result.type === "done" && result.value).toBe("fan-out-started");

    // Both futures were handed back to the generator as Future instances.
    expect(receivedFutures.length).toBe(2);
    expect(receivedFutures[0]).toBeInstanceOf(Future);
    expect(receivedFutures[1]).toBeInstanceOf(Future);

    // Futures are settled after the engine flushed them.
    await expect((receivedFutures[0] as Future<number>).promise).resolves.toBe(30);
    await expect((receivedFutures[1] as Future<number>).promise).resolves.toBe(70);
  });

  it("child IDs are deterministic: <parent>.<seq>", async () => {
    const network = new LocalNetwork();
    const registry = new FunctionRegistry();
    const parentId = "begin-run-ids";

    await network.send({
      kind: "promise.create",
      head: { corrId: "", version: "" },
      data: {
        id: parentId,
        timeoutAt: Date.now() + 60_000,
        param: {},
        tags: {},
      },
    });

    const { Context } = await import("../src/context.js");
    const ctx = new Context({
      corrId: parentId,
      attempt: 0,
      network,
      codec: defaultCodec,
      pid: "test-pid",
      ttl: 30_000,
      group: "test",
      registry,
    });

    const capturedIds: string[] = [];

    function* parentFn(ctx: Context): Generator<Effect, void, unknown> {
      const fa: Future<number> = yield* ctx.beginRun(async () => 1);
      const fb: Future<number> = yield* ctx.beginRun(async () => 2);
      capturedIds.push(fa.id, fb.id);
    }

    const gen = parentFn(ctx);
    await runCoroutine(parentId, gen, {
      network,
      codec: defaultCodec,
      pid: "test-pid",
      ttl: 30_000,
      group: "test",
      registry,
      preload: [],
    });

    expect(capturedIds[0]).toBe(`${parentId}.0`);
    expect(capturedIds[1]).toBe(`${parentId}.1`);
  });

  it("fan-out executes children without sequential blocking (both children run)", async () => {
    const network = new LocalNetwork();
    const registry = new FunctionRegistry();
    const parentId = "begin-run-concurrent";

    await network.send({
      kind: "promise.create",
      head: { corrId: "", version: "" },
      data: {
        id: parentId,
        timeoutAt: Date.now() + 60_000,
        param: {},
        tags: {},
      },
    });

    const executionOrder: number[] = [];

    const { Context } = await import("../src/context.js");
    const ctx = new Context({
      corrId: parentId,
      attempt: 0,
      network,
      codec: defaultCodec,
      pid: "test-pid",
      ttl: 30_000,
      group: "test",
      registry,
    });

    function* parentFn(ctx: Context): Generator<Effect, void, unknown> {
      // Both children start concurrently; neither blocks the other.
      yield* ctx.beginRun(async () => {
        executionOrder.push(1);
        return 10;
      });
      yield* ctx.beginRun(async () => {
        executionOrder.push(2);
        return 20;
      });
      // Generator returns; engine flushes both children.
    }

    const gen = parentFn(ctx);
    const result = await runCoroutine(parentId, gen, {
      network,
      codec: defaultCodec,
      pid: "test-pid",
      ttl: 30_000,
      group: "test",
      registry,
      preload: [],
    });

    expect(result.type).toBe("done");

    // Both children executed.
    expect(executionOrder).toContain(1);
    expect(executionOrder).toContain(2);
    expect(executionOrder.length).toBe(2);
  });

  it("child promises are settled in LocalNetwork after fan-out completes", async () => {
    const network = new LocalNetwork();
    const registry = new FunctionRegistry();
    const parentId = "begin-run-settle";

    await network.send({
      kind: "promise.create",
      head: { corrId: "", version: "" },
      data: {
        id: parentId,
        timeoutAt: Date.now() + 60_000,
        param: {},
        tags: {},
      },
    });

    const { Context } = await import("../src/context.js");
    const ctx = new Context({
      corrId: parentId,
      attempt: 0,
      network,
      codec: defaultCodec,
      pid: "test-pid",
      ttl: 30_000,
      group: "test",
      registry,
    });

    function* parentFn(ctx: Context): Generator<Effect, void, unknown> {
      yield* ctx.beginRun(async () => "hello");
      yield* ctx.beginRun(async () => "world");
    }

    const gen = parentFn(ctx);
    const result = await runCoroutine(parentId, gen, {
      network,
      codec: defaultCodec,
      pid: "test-pid",
      ttl: 30_000,
      group: "test",
      registry,
      preload: [],
    });

    expect(result.type).toBe("done");

    // Both child promises should be resolved in the local backend.
    const child0Resp = await network.send<{ id: string }, { promise: { state: string } }>({
      kind: "promise.get",
      head: { corrId: "", version: "" },
      data: { id: `${parentId}.0` },
    });
    const child1Resp = await network.send<{ id: string }, { promise: { state: string } }>({
      kind: "promise.get",
      head: { corrId: "", version: "" },
      data: { id: `${parentId}.1` },
    });

    expect(child0Resp.data.promise.state).toBe("resolved");
    expect(child1Resp.data.promise.state).toBe("resolved");
  });

  it("mixing ctx.run (blocking) and ctx.beginRun (non-blocking) in same generator", async () => {
    const network = new LocalNetwork();
    const registry = new FunctionRegistry();
    const parentId = "begin-run-mixed";

    await network.send({
      kind: "promise.create",
      head: { corrId: "", version: "" },
      data: {
        id: parentId,
        timeoutAt: Date.now() + 60_000,
        param: {},
        tags: {},
      },
    });

    const { Context } = await import("../src/context.js");
    const ctx = new Context({
      corrId: parentId,
      attempt: 0,
      network,
      codec: defaultCodec,
      pid: "test-pid",
      ttl: 30_000,
      group: "test",
      registry,
    });

    function* parentFn(ctx: Context): Generator<Effect, number, unknown> {
      // Sequential blocking child.
      const blocking: number = yield* ctx.run(async (_c, x: unknown) => (x as number) + 1, 9);
      // Two non-blocking fan-out children.
      const fa: Future<number> = yield* ctx.beginRun(async () => 100);
      const fb: Future<number> = yield* ctx.beginRun(async () => 200);
      // Generator returns; engine flushes fa+fb.
      // Return the blocking result only (futures settle in background).
      return blocking;
    }

    const gen = parentFn(ctx);
    const result = await runCoroutine(parentId, gen, {
      network,
      codec: defaultCodec,
      pid: "test-pid",
      ttl: 30_000,
      group: "test",
      registry,
      preload: [],
    });

    expect(result.type).toBe("done");
    expect(result.type === "done" && result.value).toBe(10); // 9+1

    // Non-blocking children were flushed.
    const child1Resp = await network.send<{ id: string }, { promise: { state: string } }>({
      kind: "promise.get",
      head: { corrId: "", version: "" },
      data: { id: `${parentId}.1` },
    });
    const child2Resp = await network.send<{ id: string }, { promise: { state: string } }>({
      kind: "promise.get",
      head: { corrId: "", version: "" },
      data: { id: `${parentId}.2` },
    });

    expect(child1Resp.data.promise.state).toBe("resolved");
    expect(child2Resp.data.promise.state).toBe("resolved");
  });
});
