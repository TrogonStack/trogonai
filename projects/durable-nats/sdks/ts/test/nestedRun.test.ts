/**
 * nestedRun.test.ts
 *
 * Tests generator functions with chained yield* ctx.run() calls.
 * Uses LocalNetwork; no Docker required.
 */

import { describe, it, expect } from "vitest";
import { Client } from "../src/client.js";
import type { Context } from "../src/context.js";

describe("nested durable execution", () => {
  it("runs a generator with a single yield* ctx.run(child)", async () => {
    const r = Client.local({ group: "nested-test" });

    r.register("double", async (_ctx, n: unknown) => (n as number) * 2);

    r.register("doubleAndAdd", function* (ctx: Context, n: unknown) {
      const doubled: number = yield* ctx.run(
        async (_c, x: unknown) => (x as number) * 2,
        n,
      );
      return doubled + 1;
    } as unknown as (ctx: unknown, ...args: unknown[]) => unknown);

    const handle = await r.run("nested-1", "doubleAndAdd", [5]);
    const result = await handle.result();
    expect(result).toBe(11); // 5*2 + 1
  });

  it("chains multiple yield* ctx.run() calls", async () => {
    const r = Client.local({ group: "nested-test" });

    r.register("step", async (_ctx, x: unknown) => (x as number) + 10);

    r.register("chain3", function* (ctx: Context, n: unknown) {
      const a: number = yield* ctx.run(
        async (_c, x: unknown) => (x as number) + 10,
        n,
      );
      const b: number = yield* ctx.run(
        async (_c, x: unknown) => (x as number) + 10,
        a,
      );
      const c: number = yield* ctx.run(
        async (_c, x: unknown) => (x as number) + 10,
        b,
      );
      return c;
    } as unknown as (ctx: unknown, ...args: unknown[]) => unknown);

    const handle = await r.run("chain-1", "chain3", [0]);
    const result = await handle.result();
    expect(result).toBe(30); // 0+10+10+10
  });

  it("supports nested generators calling generators", async () => {
    const r = Client.local({ group: "nested-gen-test" });

    function* inner(ctx: Context, x: unknown): Generator<unknown, number, unknown> {
      const doubled: number = yield* ctx.run(
        async (_c, v: unknown) => (v as number) * 2,
        x,
      );
      return doubled;
    }

    function* outer(ctx: Context, x: unknown): Generator<unknown, number, unknown> {
      const innerResult: number = yield* ctx.run(
        inner as unknown as (ctx: Context, ...args: unknown[]) => number,
        x,
      );
      return innerResult + 100;
    }

    r.register("outer", outer as unknown as (ctx: unknown, ...args: unknown[]) => unknown);

    const handle = await r.run("outer-1", "outer", [5]);
    const result = await handle.result();
    expect(result).toBe(110); // 5*2 + 100
  });
});
