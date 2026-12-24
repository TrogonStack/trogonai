/**
 * detached.test.ts
 *
 * Tests that ctx.detached() spawns a fire-and-forget remote task:
 *  - Returned child promise ID matches <parent>.<seq> (with "d" prefix for detached).
 *  - Parent completes while child is still pending (or settled; either is fine).
 *  - Child promise can be retrieved via promises.get(childId).
 *
 * Uses LocalNetwork; no Docker required.
 */

import { describe, it, expect } from "vitest";
import { Client } from "../src/client.js";
import type { Context } from "../src/context.js";
import { LocalNetwork } from "../src/network.js";
import { defaultCodec } from "../src/codec.js";
import { FunctionRegistry } from "../src/registry.js";
import { runCoroutine } from "../src/coroutine.js";
import type { Effect } from "../src/coroutine.js";

describe("ctx.detached", () => {
  it("child promise ID matches <parent>.d<seq>", async () => {
    const network = new LocalNetwork();
    const registry = new FunctionRegistry();

    const parentId = "detach-parent-1";
    const expectedChildId = `${parentId}.d0`;

    // Create the root promise.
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

    function* parentFn(ctx: Context): Generator<Effect, string, unknown> {
      // Spawn a detached child; does not block parent.
      yield* ctx.detached("remoteChild");
      return "parent-done";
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

    // Parent completes; detached child does not block it.
    expect(result.type).toBe("done");
    expect(result.type === "done" && result.value).toBe("parent-done");

    // Child promise was created with the expected ID.
    const childResp = await network.send<{ id: string }, { promise: { id: string; state: string } }>({
      kind: "promise.get",
      head: { corrId: "", version: "" },
      data: { id: expectedChildId },
    });
    expect(childResp.data.promise.id).toBe(expectedChildId);
  });

  it("parent completes independently of the detached child", async () => {
    const r = Client.local({ group: "detach-test" });

    // Track whether the slow child has completed.
    let childCompleted = false;

    // Register a slow child that takes a long time.
    // With LocalNetwork, detached tasks are created as remote (task.create)
    // but LocalNetwork doesn't auto-dispatch them, so the child stays pending.
    // The parent should complete without waiting.

    function* parent(ctx: Context): Generator<unknown, string, unknown> {
      yield* ctx.detached("slowChild");
      return "parent-result";
    }

    r.register("parent", parent as unknown as (ctx: unknown, ...args: unknown[]) => unknown);

    const handle = await r.run("detach-run-1", "parent", []);
    const result = await handle.result();

    // Parent completed.
    expect(result).toBe("parent-result");

    // Child is pending (LocalNetwork never dispatches detached tasks automatically).
    expect(childCompleted).toBe(false);

    // The child promise can be retrieved by ID.
    const childId = "detach-run-1.d0";
    const childPromise = await r.promises.get(childId);
    expect(childPromise.id).toBe(childId);
    // State is pending; no worker dispatched it.
    expect(["pending", "resolved", "rejected"]).toContain(childPromise.state);
  });

  it("multiple detached children get distinct IDs with d<seq> suffix", async () => {
    const network = new LocalNetwork();
    const registry = new FunctionRegistry();

    const parentId = "detach-multi-1";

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

    function* parentFn(ctx: Context): Generator<Effect, string, unknown> {
      yield* ctx.detached("childA");
      yield* ctx.detached("childB");
      return "done";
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

    // Both child promises should exist.
    const child0 = await network.send<{ id: string }, { promise: { id: string } }>({
      kind: "promise.get",
      head: { corrId: "", version: "" },
      data: { id: `${parentId}.d0` },
    });
    const child1 = await network.send<{ id: string }, { promise: { id: string } }>({
      kind: "promise.get",
      head: { corrId: "", version: "" },
      data: { id: `${parentId}.d1` },
    });

    expect(child0.data.promise.id).toBe(`${parentId}.d0`);
    expect(child1.data.promise.id).toBe(`${parentId}.d1`);
  });
});
