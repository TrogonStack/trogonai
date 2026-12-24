/**
 * closureDependencies.test.ts
 *
 * Proves closures replace ctx.getDependency()/setDependency() for the cases
 * that motivated DI: reaching nested ctx.step() calls, using step functions
 * defined outside the workflow body, and giving different steps different
 * dependencies without a shared global map.
 * Uses LocalNetwork; no Docker required.
 */

import { describe, it, expect } from "vitest";
import { Client } from "../src/client.js";
import type { Context } from "../src/context.js";

describe("closures as dependency injection", () => {
  it("reaches a nested ctx.step() without any DI machinery", async () => {
    const client = Client.local({ group: "closure-nested" });

    const db = {
      find: async (id: string) => ({ id, name: "Alice" }),
    };

    client.register("fetchUserWorkflow", function* (ctx: Context, userId: unknown) {
      // db is captured by this closure, then by the nested step's closure below.
      const user = yield* ctx.step(async (_c, id: unknown) => db.find(id as string), userId);
      return user;
    } as unknown as (ctx: unknown, ...args: unknown[]) => unknown);

    const handle = await client.workflows.start("fetch-1", "fetchUserWorkflow", ["alice"]);
    const result = await handle.result();

    expect(result).toEqual({ id: "alice", name: "Alice" });
  });

  it("takes a step factory defined outside the workflow, parameterized by its dependency", async () => {
    const client = Client.local({ group: "closure-factory" });

    const db = {
      find: async (id: string) => ({ id, name: "Alice" }),
    };

    // Defined once, outside any workflow, parameterized by the dependency it needs.
    const fetchUserStep = (db: { find: (id: string) => Promise<unknown> }) =>
      async (_c: Context, id: unknown) => db.find(id as string);

    client.register("fetchUserWorkflow", function* (ctx: Context, userId: unknown) {
      const user = yield* ctx.step(fetchUserStep(db), userId);
      return user;
    } as unknown as (ctx: unknown, ...args: unknown[]) => unknown);

    const handle = await client.workflows.start("fetch-factory-1", "fetchUserWorkflow", ["alice"]);
    const result = await handle.result();

    expect(result).toEqual({ id: "alice", name: "Alice" });
  });

  it("gives sibling steps different dependencies via distinct closures", async () => {
    const client = Client.local({ group: "closure-distinct" });

    const primaryDb = { query: async () => "primary result" };
    const auditDb = { query: async () => "audit result" };

    client.register("dualDbWorkflow", function* (ctx: Context) {
      const primary = yield* ctx.step(async () => primaryDb.query());
      const audit = yield* ctx.step(async () => auditDb.query());
      return { primary, audit };
    } as unknown as (ctx: unknown, ...args: unknown[]) => unknown);

    const handle = await client.workflows.start("dual-1", "dualDbWorkflow", []);
    const result = await handle.result();

    expect(result).toEqual({ primary: "primary result", audit: "audit result" });
  });

  it("isolates dependencies across separate Client instances", async () => {
    const clientA = Client.local({ group: "closure-a" });
    const clientB = Client.local({ group: "closure-b" });

    let callsA = 0;
    let callsB = 0;

    clientA.register("track", async () => {
      callsA++;
      return "a";
    });
    clientB.register("track", async () => {
      callsB++;
      return "b";
    });

    const handleA = await clientA.workflows.start("track-a", "track", []);
    const handleB = await clientB.workflows.start("track-b", "track", []);

    expect(await handleA.result()).toBe("a");
    expect(await handleB.result()).toBe("b");
    expect(callsA).toBe(1);
    expect(callsB).toBe(1);
  });
});
