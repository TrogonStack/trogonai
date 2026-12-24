import { describe, it, expect, vi, afterEach } from "vitest";
import { Context } from "../src/context.js";
import { FunctionRegistry } from "../src/registry.js";
import { NondeterminismError, replay, type ReplayOutcome } from "../src/index.js";
import {
  SpyNetwork,
  attempt,
  createPromise,
  getPromise,
  setupTask,
  sleep,
  startWorker,
} from "./helpers/replayHarness.js";

function registryWith(entries: Record<string, unknown>): FunctionRegistry {
  const registry = new FunctionRegistry();
  for (const [name, fn] of Object.entries(entries)) {
    registry.register(name, fn as (...args: unknown[]) => unknown);
  }
  return registry;
}

async function charge(_ctx: Context, amount: unknown): Promise<unknown> {
  return { charged: amount };
}

async function audit(_ctx: Context, note: unknown): Promise<unknown> {
  return { noted: note };
}

const twoSteps = (amount: number) =>
  registryWith({
    wf: function* (ctx: Context) {
      yield* ctx.step(charge, amount);
      yield* ctx.step(audit, "x");
      return "done";
    },
  });

afterEach(() => {
  vi.restoreAllMocks();
});

describe("argument check", () => {
  it("diverges when a step is called with different arguments", async () => {
    const network = new SpyNetwork();
    await attempt(network, twoSteps(1), "arg-1", "wf");

    const error = (await attempt(network, twoSteps(2), "arg-1", "wf").catch((e: unknown) => e)) as NondeterminismError;

    expect(error).toBeInstanceOf(NondeterminismError);
    expect(error.childId).toBe("arg-1.0");
    expect(error.mismatch.kind).toBe("args");
    const stored = (await getPromise(network, "arg-1.0"))?.tags["workflow:args"];
    expect(stored).toMatch(/^[0-9a-f]{64}$/);
    expect(error.mismatch).toMatchObject({ expected: stored });
  });

  it("diverges for rpc and detached calls", async () => {
    const network = new SpyNetwork();
    const build = (n: number) =>
      registryWith({
        wf: function* (ctx: Context) {
          yield* ctx.detached("job", n);
          yield* ctx.rpc("remote", n);
          return "done";
        },
      });
    await attempt(network, build(1), "arg-2", "wf");

    const error = (await attempt(network, build(2), "arg-2", "wf").catch((e: unknown) => e)) as NondeterminismError;

    expect(error).toBeInstanceOf(NondeterminismError);
    expect(error.childId).toBe("arg-2.d0");
    expect(error.mismatch.kind).toBe("args");
  });

  it("passes with equal arguments", async () => {
    const network = new SpyNetwork();
    await attempt(network, twoSteps(1), "arg-3", "wf");

    const again = await attempt(network, twoSteps(1), "arg-3", "wf");

    expect(again).toEqual({ type: "done", value: "done" });
  });

  it("skips a stored child without the tag", async () => {
    const network = new SpyNetwork();
    await createPromise(network, "arg-4", { "workflow:fn": "wf" });
    await createPromise(network, "arg-4.0", { "workflow:invoke": "charge", "workflow:fn": "charge" });
    await createPromise(network, "arg-4.1", { "workflow:invoke": "audit", "workflow:fn": "audit" });

    const result = await attempt(network, twoSteps(99), "arg-4", "wf");

    expect(result.type).not.toBe("error");
  });

  it("ignores object key order", async () => {
    const network = new SpyNetwork();
    const build = (arg: unknown) =>
      registryWith({
        wf: function* (ctx: Context) {
          yield* ctx.step(charge, arg);
          return "done";
        },
      });
    await attempt(network, build({ a: 1, b: { c: 2, d: [{ x: 1, y: 2 }] } }), "arg-6", "wf");

    const again = await attempt(network, build({ b: { d: [{ y: 2, x: 1 }], c: 2 }, a: 1 }), "arg-6", "wf");

    expect(again).toEqual({ type: "done", value: "done" });
  });

  it("does not create a child effect when the codec cannot encode arguments", () => {
    const failure = new Error("encryptor configured");
    const stub = {
      encode: () => {
        throw failure;
      },
      decode: () => [],
    };
    const ctx = new Context({
      corrId: "arg-7",
      attempt: 0,
      network: new SpyNetwork(),
      codec: stub,
      pid: "t",
      ttl: 1,
      group: "g",
      registry: new FunctionRegistry(),
    });
    expect(() => ctx.step(charge, 1).next()).toThrow(failure);
  });

  it("checks identity before arguments", async () => {
    const network = new SpyNetwork();
    await attempt(network, twoSteps(1), "arg-5", "wf");
    const other = registryWith({
      wf: function* (ctx: Context) {
        yield* ctx.step(audit, 2);
        return "done";
      },
    });

    const error = (await attempt(network, other, "arg-5", "wf").catch((e: unknown) => e)) as NondeterminismError;

    expect(error.mismatch.kind).toBe("identity");
  });
});

describe("unconsumed journal", () => {
  const early = registryWith({
    wf: function* (ctx: Context) {
      yield* ctx.step(charge, 1);
      return "early";
    },
  });

  it("diverges when the function returns with stored children left", async () => {
    const network = new SpyNetwork();
    await attempt(network, twoSteps(1), "unc-1", "wf");

    const error = (await attempt(network, early, "unc-1", "wf").catch((e: unknown) => e)) as NondeterminismError;

    expect(error).toBeInstanceOf(NondeterminismError);
    expect(error.mismatch.kind).toBe("unconsumed");
    expect(error.childId).toBe("unc-1.1");
    expect(error.expected).toEqual({ kind: "function", name: "audit" });
    expect(error.found).toEqual({ kind: "returned" });
  });

  it("diverges when the function throws with stored children left", async () => {
    const network = new SpyNetwork();
    await attempt(network, twoSteps(1), "unc-2", "wf");
    const throwing = registryWith({
      wf: function* (ctx: Context) {
        yield* ctx.step(charge, 1);
        throw new Error("boom");
      },
    });

    const error = (await attempt(network, throwing, "unc-2", "wf").catch((e: unknown) => e)) as NondeterminismError;

    expect(error.mismatch.kind).toBe("unconsumed");
  });

  it("is not triggered by version, now or random markers", async () => {
    const network = new SpyNetwork();
    const marked = registryWith({
      wf: function* (ctx: Context) {
        yield* ctx.version("change", 1);
        yield* ctx.step(charge, 1);
        yield* ctx.now();
        yield* ctx.random();
        return "done";
      },
    });
    await attempt(network, marked, "unc-3", "wf");

    const again = await attempt(network, marked, "unc-3", "wf");

    expect(again).toEqual({ type: "done", value: "done" });
  });

  it("sees detached and pending beginStep positions the function claimed", async () => {
    const network = new SpyNetwork();
    const full = registryWith({
      wf: function* (ctx: Context) {
        yield* ctx.detached("job", 1);
        yield* ctx.beginStep(charge, 1);
        yield* ctx.beginStep(audit, 1);
        return "done";
      },
    });
    await attempt(network, full, "unc-5", "wf");
    expect(await attempt(network, full, "unc-5", "wf")).toEqual({ type: "done", value: "done" });

    const shorter = registryWith({
      wf: function* (ctx: Context) {
        yield* ctx.detached("job", 1);
        yield* ctx.beginStep(charge, 1);
        return "done";
      },
    });
    const error = (await attempt(network, shorter, "unc-5", "wf").catch((e: unknown) => e)) as NondeterminismError;
    expect(error.mismatch.kind).toBe("unconsumed");
    expect(error.childId).toBe("unc-5.2");
  });

  it("does not trigger when the whole journal is consumed", async () => {
    const network = new SpyNetwork();
    await attempt(network, twoSteps(1), "unc-4", "wf");

    expect(await attempt(network, twoSteps(1), "unc-4", "wf")).toEqual({ type: "done", value: "done" });
  });
});

describe("replay debugger", () => {
  async function diverged(network: SpyNetwork, registry: FunctionRegistry, root: string) {
    const report = await replay({ network, registry, rootId: root });
    expect(report.outcome.type).toBe("diverged");
    return (report.outcome as Extract<ReplayOutcome, { type: "diverged" }>).error;
  }

  it("reports an argument mismatch", async () => {
    const network = new SpyNetwork();
    await attempt(network, twoSteps(1), "rs-1", "wf");

    const error = await diverged(network, twoSteps(2), "rs-1");

    expect(error.mismatch.kind).toBe("args");
    expect(error.childId).toBe("rs-1.0");
  });

  it("reports an unconsumed journal", async () => {
    const network = new SpyNetwork();
    await attempt(network, twoSteps(1), "rs-2", "wf");
    const early = registryWith({
      wf: function* (ctx: Context) {
        yield* ctx.step(charge, 1);
        return "early";
      },
    });

    const error = await diverged(network, early, "rs-2");

    expect(error.mismatch.kind).toBe("unconsumed");
    expect(error.childId).toBe("rs-2.1");
  });
});

describe("worker", () => {
  it("releases the task on an unconsumed journal and never settles it", async () => {
    const network = new SpyNetwork();
    const errors = vi.spyOn(console, "error").mockImplementation(() => undefined);
    let releases = 0;
    network.intercept((env) => {
      if (env.kind === "task.release" && ++releases >= 3) {
        return { kind: "task.release", head: { corrId: "", status: 200, version: "" }, data: {} };
      }
      return undefined;
    });
    const worker = await startWorker(network, "strict-worker", (w) => {
      w.register("wf", function* (ctx: Context) {
        yield* ctx.step(charge, 1);
        return "early";
      } as never);
    });
    await createPromise(network, "sw-1.0", { "workflow:invoke": "charge", "workflow:fn": "charge" });
    await createPromise(network, "sw-1.1", { "workflow:invoke": "audit", "workflow:fn": "audit" });
    await setupTask(network, "sw-1", "wf", "strict-worker-pid", "strict-worker");
    await sleep(200);

    expect(releases).toBeGreaterThanOrEqual(1);
    expect((await getPromise(network, "sw-1"))?.state).toBe("pending");
    expect(errors.mock.calls.map((c) => c.join(" ")).join("\n")).toContain("sw-1.1");
    await worker.stop();
  });
});
