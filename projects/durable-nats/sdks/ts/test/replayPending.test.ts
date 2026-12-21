import { describe, it, expect } from "vitest";
import { Context } from "../src/context.js";
import { FunctionRegistry } from "../src/registry.js";
import { replayPending } from "../src/index.js";
import { SpyNetwork, attempt } from "./helpers/replayHarness.js";
import { getPromise } from "./helpers/replayHarness.js";

async function charge(_ctx: Context, amount: unknown): Promise<unknown> {
  return { charged: amount };
}

async function refund(_ctx: Context, amount: unknown): Promise<unknown> {
  return { refunded: amount };
}

function registryWith(fn: unknown): FunctionRegistry {
  const registry = new FunctionRegistry();
  registry.register("checkout", fn as (...args: unknown[]) => unknown);
  return registry;
}

const v1 = registryWith(function* (ctx: Context) {
  yield* ctx.step(charge, 1);
  yield* ctx.sleep(60_000);
  return "done";
});

async function seed(network: SpyNetwork, ids: string[]): Promise<void> {
  for (const id of ids) await attempt(network, v1, id, "checkout");
}

describe("replayPending", () => {
  it("is safe when every pending run replays to the frontier", async () => {
    const network = new SpyNetwork();
    await seed(network, ["rp-a", "rp-b"]);

    const summary = await replayPending({ network, registry: v1, fnName: "checkout" });

    expect(summary.runs.map((r) => r.rootId)).toEqual(["rp-a", "rp-b"]);
    expect(summary.counts).toEqual({ completed: 0, failed: 0, diverged: 0, "new-effect": 0, frontier: 2 });
    expect(summary.safeToDeploy).toBe(true);
    expect(summary.truncated).toBe(false);
    expect(summary.inventoryUncertain).toBe(false);
  });

  it("reports mixed outcomes and refuses the verdict on divergence or a new effect", async () => {
    const network = new SpyNetwork();
    await seed(network, ["rp-1", "rp-2"]);
    const diverging = registryWith(function* (ctx: Context) {
      yield* ctx.step(refund, 1);
      return "done";
    });
    const adding = registryWith(function* (ctx: Context) {
      yield* ctx.step(charge, 1);
      yield* ctx.sleep(60_000);
      yield* ctx.step(refund, 1);
      return "done";
    });
    const early = registryWith(function* (ctx: Context) {
      yield* ctx.step(charge, 1);
      yield* ctx.sleep(60_000);
      return "done";
    });

    const d = await replayPending({ network, registry: diverging, fnName: "checkout" });
    const a = await replayPending({ network, registry: adding, fnName: "checkout" });
    const e = await replayPending({ network, registry: early, fnName: "checkout" });

    expect(d.counts.diverged).toBe(2);
    expect(d.safeToDeploy).toBe(false);
    expect(a.counts.frontier).toBe(2);
    expect(a.safeToDeploy).toBe(true);
    expect(e.safeToDeploy).toBe(true);

    await network.send({
      kind: "promise.settle",
      head: { corrId: "", version: "" },
      data: { id: "rp-1.1", state: "resolved", value: {} },
    });
    const swapped = registryWith(function* (ctx: Context) {
      yield* ctx.step(charge, 1);
      yield* ctx.sleep(60_000);
      yield* ctx.step(refund, 1);
      return "done";
    });
    const m = await replayPending({ network, registry: swapped, fnName: "checkout" });
    expect(m.counts["new-effect"]).toBe(1);
    expect(m.counts.frontier).toBe(1);
    expect(m.safeToDeploy).toBe(false);
  });

  it("follows cursors across pages and honours the limit", async () => {
    const network = new SpyNetwork();
    const ids = ["rp-p1", "rp-p2", "rp-p3", "rp-p4", "rp-p5"];
    await seed(network, ids);
    const searches: unknown[] = [];
    network.intercept((env) => {
      if (env.kind === "promise.search") searches.push(env.data);
      return undefined;
    });

    const all = await replayPending({ network, registry: v1, fnName: "checkout", pageSize: 2 });
    const capped = await replayPending({ network, registry: v1, fnName: "checkout", pageSize: 2, limit: 3 });

    expect(all.runs.map((r) => r.rootId)).toEqual(ids);
    expect(searches.length).toBeGreaterThanOrEqual(3);
    expect(capped.runs).toHaveLength(3);
    expect(capped.truncated).toBe(true);
    expect(capped.safeToDeploy).toBe(false);
    expect(capped.inventoryUncertain).toBe(false);
    expect(searches[1]).toMatchObject({ inventoryToken: expect.any(String) });

    const emptyScan = await replayPending({ network, registry: v1, fnName: "checkout", limit: 0 });
    expect(emptyScan.runs).toHaveLength(0);
    expect(emptyScan.truncated).toBe(true);
    expect(emptyScan.safeToDeploy).toBe(false);
  });

  it("fails closed when pagination returns a full page without a cursor", async () => {
    const network = new SpyNetwork();
    await seed(network, ["rp-unstable-a", "rp-unstable-b"]);
    const first = await getPromise(network, "rp-unstable-a");
    if (!first) throw new Error("seeded promise missing");
    let searches = 0;
    network.intercept((env) => {
      if (env.kind !== "promise.search") return undefined;
      searches++;
      if (searches === 2) {
        return {
          head: { corrId: "", status: 200, version: "" },
          data: { promises: [first] },
        };
      }
      return undefined;
    });

    const summary = await replayPending({ network, registry: v1, fnName: "checkout", pageSize: 1 });

    expect(summary.inventoryUncertain).toBe(true);
    expect(summary.safeToDeploy).toBe(false);
  });

  it("excludes children, markers, other functions and settled runs, and never writes", async () => {
    const network = new SpyNetwork();
    const marked = registryWith(function* (ctx: Context) {
      yield* ctx.version("change", 1);
      yield* ctx.uuid();
      yield* ctx.now();
      yield* ctx.step(charge, 1);
      yield* ctx.sleep(60_000);
      return "done";
    });
    await attempt(network, marked, "rp-m", "checkout");
    await attempt(network, v1, "rp-n", "checkout");
    await network.send({
      kind: "promise.settle",
      head: { corrId: "", version: "" },
      data: { id: "rp-n", state: "resolved", value: {} },
    });
    const other = new FunctionRegistry();
    other.register("other", (function* (ctx: Context) {
      yield* ctx.step(charge, 1);
    }) as never);
    await attempt(network, other, "rp-o", "other");
    const before = network.kinds.length;

    const summary = await replayPending({ network, registry: marked, fnName: "checkout" });

    expect(summary.runs.map((r) => r.rootId)).toEqual(["rp-m"]);
    expect(new Set(network.kinds.slice(before))).toEqual(new Set(["promise.search", "promise.get"]));
  });

  it("is safe with no pending runs", async () => {
    const summary = await replayPending({ network: new SpyNetwork(), registry: v1, fnName: "checkout" });

    expect(summary.runs).toEqual([]);
    expect(summary.safeToDeploy).toBe(true);
  });
});
