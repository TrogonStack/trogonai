/**
 * replaySafety.test.ts
 *
 * Divergence detection, interrupted effects, versioning and the replay
 * debugger, per docs/replay-semantics.md. Uses LocalNetwork, no Docker.
 */

import { describe, it, expect, vi, afterEach } from "vitest";
import { defaultCodec } from "../src/codec.js";
import { NetworkError, UnrecognizedReplyError } from "../src/errors.js";
import { Context } from "../src/context.js";
import { loadJournal } from "../src/coroutine.js";
import { FunctionRegistry } from "../src/registry.js";
import { Never } from "../src/retry.js";
import type { RequestEnvelope } from "../src/wire.ts";
import {
  InterruptedError,
  NondeterminismError,
  VersionMarkerError,
  JournalLoadError,
  InflightMarkerError,
  TransientError,
  InfrastructureError,
  replay,
  type ReplayOutcome,
} from "../src/index.js";
import {
  SpyNetwork,
  attempt,
  createPromise,
  executeMessage,
  getPromise,
  runToSettlement,
  setupTask,
  settlePromise,
  sleep,
  startWorker,
  type Workflow,
} from "./helpers/replayHarness.js";

function registryWith(entries: Record<string, { fn: unknown; idempotent?: boolean }>): FunctionRegistry {
  const registry = new FunctionRegistry();
  for (const [name, { fn, idempotent }] of Object.entries(entries)) {
    registry.register(name, fn as (...args: unknown[]) => unknown, idempotent === undefined ? {} : { idempotent });
  }
  return registry;
}

async function charge(_ctx: Context, amount: unknown): Promise<unknown> {
  return { charged: amount };
}

async function refund(_ctx: Context, amount: unknown): Promise<unknown> {
  return { refunded: amount };
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe("divergence detection", () => {
  it("rejects a sleep replaced by a step and leaves the stored child alone", async () => {
    const network = new SpyNetwork();
    const v1 = registryWith({
      wf: {
        fn: function* (ctx: Context) {
          yield* ctx.step(charge, 1);
          yield* ctx.sleep(60_000);
          return "done";
        },
      },
    });
    const first = await attempt(network, v1, "div-1", "wf");
    expect(first.type).toBe("suspended");

    const v2 = registryWith({
      wf: {
        fn: function* (ctx: Context) {
          yield* ctx.step(charge, 1);
          yield* ctx.step(refund, 1);
          return "done";
        },
      },
    });
    const error = await attempt(network, v2, "div-1", "wf").catch((e: unknown) => e);

    expect(error).toBeInstanceOf(NondeterminismError);
    const divergence = error as NondeterminismError;
    expect(divergence.childId).toBe("div-1.1");
    expect(divergence.expected).toEqual({ kind: "timer" });
    expect(divergence.found).toEqual({ kind: "function", name: "refund" });
    expect((await getPromise(network, "div-1.1"))?.state).toBe("pending");
  });

  it("rejects a step replaced by a sleep", async () => {
    const network = new SpyNetwork();
    const v1 = registryWith({
      wf: {
        fn: function* (ctx: Context) {
          yield* ctx.step(charge, 1);
          return "done";
        },
      },
    });
    await attempt(network, v1, "div-2", "wf");

    const v2 = registryWith({
      wf: {
        fn: function* (ctx: Context) {
          yield* ctx.sleep(10);
          return "done";
        },
      },
    });
    const error = (await attempt(network, v2, "div-2", "wf").catch((e: unknown) => e)) as NondeterminismError;

    expect(error).toBeInstanceOf(NondeterminismError);
    expect(error.expected).toEqual({ kind: "function", name: "charge" });
    expect(error.found).toEqual({ kind: "timer" });
  });

  it("rejects a renamed function", async () => {
    const network = new SpyNetwork();
    const v1 = registryWith({
      wf: {
        fn: function* (ctx: Context) {
          return yield* ctx.step(charge, 1);
        },
      },
    });
    await attempt(network, v1, "div-3", "wf");

    const v2 = registryWith({
      wf: {
        fn: function* (ctx: Context) {
          return yield* ctx.step(refund, 1);
        },
      },
    });
    const error = (await attempt(network, v2, "div-3", "wf").catch((e: unknown) => e)) as NondeterminismError;

    expect(error).toBeInstanceOf(NondeterminismError);
    expect(error.childId).toBe("div-3.0");
    expect(error.expected).toEqual({ kind: "function", name: "charge" });
    expect(error.found).toEqual({ kind: "function", name: "refund" });
    expect((await getPromise(network, "div-3.0"))?.state).toBe("resolved");
  });

  it("keeps the same call valid across replays", async () => {
    const network = new SpyNetwork();
    const registry = registryWith({
      wf: {
        fn: function* (ctx: Context) {
          const a = yield* ctx.step(charge, 1);
          yield* ctx.sleep(60_000);
          return a;
        },
      },
    });
    await attempt(network, registry, "div-4", "wf");
    const again = await attempt(network, registry, "div-4", "wf");
    expect(again.type).toBe("suspended");
  });

  it("checks identity when promise.create returns an existing child", async () => {
    const network = new SpyNetwork();
    await createPromise(network, "div-5", { "workflow:fn": "wf" });
    await createPromise(network, "div-5.0", { "workflow:invoke": "charge" });
    network.intercept((env) => {
      if (env.kind === "promise.get" && (env.data as { id: string }).id === "div-5.0") {
        const err = new Error("not found");
        (err as unknown as { status: number }).status = 404;
        throw err;
      }
      return undefined;
    });

    const registry = registryWith({
      wf: {
        fn: function* (ctx: Context) {
          return yield* ctx.step(refund, 1);
        },
      },
    });
    const error = await attempt(network, registry, "div-5", "wf").catch((e: unknown) => e);

    expect(error).toBeInstanceOf(NondeterminismError);
  });

  it("propagates an inline child's divergence to the parent unchanged", async () => {
    const network = new SpyNetwork();
    await createPromise(network, "div-6", { "workflow:fn": "wf" });
    await createPromise(network, "div-6.0", { "workflow:invoke": "inner" });
    await createPromise(network, "div-6.0.0", { "workflow:invoke": "charge" });
    const registry = registryWith({
      wf: {
        fn: function* (ctx: Context) {
          return yield* ctx.step(function* inner(innerCtx: Context) {
            return yield* innerCtx.step(refund, 1);
          } as never);
        },
      },
    });

    const error = await attempt(network, registry, "div-6", "wf").catch((e: unknown) => e);

    expect(error).toBeInstanceOf(NondeterminismError);
    expect((error as NondeterminismError).childId).toBe("div-6.0.0");
    expect((await getPromise(network, "div-6.0"))?.state).toBe("pending");
  });
});

describe("worker on divergence", () => {
  it("releases the task, logs at error level and never settles or consumes retries", async () => {
    const network = new SpyNetwork();
    const errors = vi.spyOn(console, "error").mockImplementation(() => undefined);
    const debug = vi.spyOn(console, "debug").mockImplementation(() => undefined);
    let releases = 0;
    network.intercept((env) => {
      if (env.kind === "task.release" && ++releases >= 3) {
        return { kind: "task.release", head: { corrId: "", status: 200, version: "" }, data: {} };
      }
      return undefined;
    });

    const worker = await startWorker(network, "div-worker", (w) => {
      w.register(
        "wf",
        function* (ctx: Context) {
          return yield* ctx.step(refund, 1);
        } as never,
        { retry: new (class {
          readonly policyId = "replay-safety-never";

          nextDelayMs(attemptNo: number): number | null {
            return attemptNo === 0 ? 0 : null;
          }
        })() as never },
      );
    });
    await setupTask(network, "div-w", "wf", "div-worker-pid", "div-worker");
    await createPromise(network, "div-w.0", { "workflow:invoke": "charge" });
    network.publish("workers.div-worker", executeMessage("div-w", 1));
    await sleep(200);

    expect(releases).toBeGreaterThanOrEqual(3);
    expect((await getPromise(network, "div-w"))?.state).toBe("pending");
    const logged = errors.mock.calls.map((c) => c.join(" ")).join("\n");
    expect(logged).toContain("div-w");
    expect(logged).toContain("div-w.0");
    expect(logged).toContain('function "charge"');
    expect(logged).toContain('function "refund"');
    await worker.stop();
  });
});

describe("replay signal calls", () => {
  it("halts at signalBind with a new-effect reason and sends nothing", async () => {
    const network = new SpyNetwork();
    const registry = registryWith({
      wf: {
        fn: function* (ctx: Context) {
          return yield* ctx.signalBind("inbox", 1);
        },
      },
    });
    await createPromise(network, "sig-bind", { "workflow:fn": "wf" });

    const report = await replay({ network, registry, rootId: "sig-bind" });

    expect(report.outcome).toEqual({
      type: "new-effect",
      childId: "sig-bind/signal.bind/inbox/1",
    });
    expect(report.calls).toContainEqual({
      seq: null,
      childId: "sig-bind/signal.bind/inbox/1",
      kind: "signal-bind",
      fnName: undefined,
      stored: { state: "absent" },
    });
    expect(network.kinds.filter((kind) => kind.startsWith("signal."))).toEqual([]);
  });

  it("halts at signalReceive with a new-effect reason and sends nothing", async () => {
    const network = new SpyNetwork();
    const registry = registryWith({
      wf: {
        fn: function* (ctx: Context) {
          return yield* ctx.signalReceive("inbox", "approval", {
            generation: 1,
            wait: true,
          });
        },
      },
    });
    await createPromise(network, "sig-receive", { "workflow:fn": "wf" });

    const report = await replay({ network, registry, rootId: "sig-receive" });

    expect(report.outcome).toEqual({
      type: "new-effect",
      childId: "sig-receive/signal.receive/inbox/approval",
    });
    expect(report.calls).toContainEqual({
      seq: null,
      childId: "sig-receive/signal.receive/inbox/approval",
      kind: "signal-receive",
      fnName: undefined,
      stored: { state: "absent" },
    });
    expect(network.kinds.filter((kind) => kind.startsWith("signal."))).toEqual([]);
  });
});

describe("interrupted effects", () => {
  async function seedInterrupted(network: SpyNetwork, root: string): Promise<void> {
    await createPromise(network, root, { "workflow:fn": "wf" });
    await createPromise(network, `${root}.0`, { "workflow:invoke": "pay" });
  }

  it("reports an interrupted inline child without running the function", async () => {
    const network = new SpyNetwork();
    await seedInterrupted(network, "int-1");
    const pay = vi.fn(async () => "paid");
    const registry = registryWith({
      pay: { fn: pay, idempotent: false },
      wf: {
        fn: function* (ctx: Context) {
          try {
            return yield* ctx.step(function pay() {} as never);
          } catch (e) {
            return e;
          }
        },
      },
    });

    const result = await attempt(network, registry, "int-1", "wf");

    expect(result.type).toBe("done");
    const error = (result as { value: unknown }).value as InterruptedError;
    expect(error).toBeInstanceOf(InterruptedError);
    expect(error.childId).toBe("int-1.0");
    expect(pay).not.toHaveBeenCalled();
    const child = await getPromise(network, "int-1.0");
    expect(child?.state).toBe("rejected");
    expect(child?.value.headers?.["workflow:error"]).toBe("interrupted");
  });

  it("maps a settled interrupted child on later replays", async () => {
    const network = new SpyNetwork();
    await seedInterrupted(network, "int-2");
    const registry = registryWith({
      pay: { fn: async () => "paid", idempotent: false },
      wf: {
        fn: function* (ctx: Context) {
          try {
            return yield* ctx.step(function pay() {} as never);
          } catch (e) {
            return e;
          }
        },
      },
    });
    await attempt(network, registry, "int-2", "wf");

    const again = await attempt(network, registry, "int-2", "wf");

    expect((again as { value: unknown }).value).toBeInstanceOf(InterruptedError);
  });

  it("keeps rerunning idempotent functions, which is the default", async () => {
    const network = new SpyNetwork();
    await seedInterrupted(network, "int-3");
    const pay = vi.fn(async () => "paid");
    const registry = registryWith({
      pay: { fn: pay },
      wf: {
        fn: function* (ctx: Context) {
          return yield* ctx.step(function pay() {} as never);
        },
      },
    });

    const result = await attempt(network, registry, "int-3", "wf");

    expect(registry.get("pay")?.idempotent).toBe(true);
    expect(result).toEqual({ type: "done", value: "paid" });
    expect(pay).toHaveBeenCalledTimes(1);
  });

  it("does not interrupt a child created during the current attempt", async () => {
    const network = new SpyNetwork();
    const pay = vi.fn(async () => "paid");
    const registry = registryWith({
      pay: { fn: pay, idempotent: false },
      wf: {
        fn: function* (ctx: Context) {
          return yield* ctx.step(function pay() {} as never);
        },
      },
    });

    const result = await attempt(network, registry, "int-4", "wf");

    expect(result).toEqual({ type: "done", value: "paid" });
    expect(pay).toHaveBeenCalledTimes(1);
  });
});

describe("worker in-flight markers", () => {
  async function deliver(network: SpyNetwork, group: string, taskId: string, fn: () => unknown, idempotent?: boolean) {
    const worker = await startWorker(network, group, (w) => {
      w.register("job", fn as never, idempotent === undefined ? {} : { idempotent });
    });
    await setupTask(network, taskId, "job", `${group}-pid`, group);
    network.publish(`workers.${group}`, executeMessage(taskId, 1));
    await sleep(100);
    return worker;
  }

  it("writes a resolved marker around a run of a non-idempotent function", async () => {
    const network = new SpyNetwork();
    const job = vi.fn(async () => "ok");

    const worker = await deliver(network, "inflight-a", "task-a", job, false);

    expect(job).toHaveBeenCalledTimes(1);
    const marker = await getPromise(network, "task-a.inflight.0");
    expect(marker?.state).toBe("resolved");
    expect(marker?.tags["workflow:marker"]).toBe("inflight");
    expect(marker?.tags["workflow:target"]).toBeUndefined();
    expect((await getPromise(network, "task-a"))?.state).toBe("resolved");
    await worker.stop();
  });

  it("opens the next marker on a later delivery after a resolved one", async () => {
    const network = new SpyNetwork();
    await createPromise(network, "task-b.inflight.0", { "workflow:marker": "inflight" });
    await settlePromise(network, "task-b.inflight.0", "resolved", {});
    const job = vi.fn(async () => "ok");

    const worker = await deliver(network, "inflight-b", "task-b", job, false);

    expect(job).toHaveBeenCalledTimes(1);
    expect((await getPromise(network, "task-b.inflight.1"))?.state).toBe("resolved");
    await worker.stop();
  });

  it("rejects the task as interrupted when the last marker is still pending", async () => {
    const network = new SpyNetwork();
    await createPromise(network, "task-c.inflight.0", { "workflow:marker": "inflight" });
    const job = vi.fn(async () => "ok");

    const worker = await deliver(network, "inflight-c", "task-c", job, false);

    expect(job).not.toHaveBeenCalled();
    const task = await getPromise(network, "task-c");
    expect(task?.state).toBe("rejected");
    expect(task?.value.headers?.["workflow:error"]).toBe("interrupted");
    expect((await getPromise(network, "task-c.inflight.0"))?.state).toBe("resolved");
    expect(await getPromise(network, "task-c.inflight.1")).toBeUndefined();
    await worker.stop();
  });

  it("resolves the marker when the function fails", async () => {
    const network = new SpyNetwork();
    const job = vi.fn(async () => {
      throw new Error("boom");
    });

    const worker = await startWorker(network, "inflight-d", (w) => {
      w.register("job", job as never, {
        idempotent: false,
        retry: { policyId: "replay-safety-job", nextDelayMs: (n: number) => (n === 0 ? 0 : null) },
      });
    });
    await setupTask(network, "task-d", "job", "inflight-d-pid", "inflight-d");
    network.publish("workers.inflight-d", executeMessage("task-d", 1));
    await sleep(100);

    expect((await getPromise(network, "task-d.inflight.0"))?.state).toBe("resolved");
    await worker.stop();
  });

  it("writes no markers for idempotent functions", async () => {
    const network = new SpyNetwork();
    const job = vi.fn(async () => "ok");

    const worker = await deliver(network, "inflight-e", "task-e", job);

    expect(job).toHaveBeenCalledTimes(1);
    expect(await getPromise(network, "task-e.inflight.0")).toBeUndefined();
    await worker.stop();
  });

  it("does not rerun an unsafe effect after its fulfillment failed", async () => {
    const network = new SpyNetwork();
    const taskId = "commit-failure";
    const group = "commit-failure";
    const job = vi.fn(async () => "charged");
    await setupTask(network, taskId, "job", `${group}-pid`, group);
    let unavailable = true;
    network.intercept((env) => {
      if (unavailable && env.kind === "task.fulfill") throw new NetworkError("offline");
      if (unavailable && env.kind === "task.release") {
        return { kind: env.kind, head: { corrId: "", status: 200, version: "" }, data: {} };
      }
      return undefined;
    });
    const worker = await startWorker(network, group, (w) => w.register("job", job, { idempotent: false }));
    try {
      network.publish(`workers.${group}`, executeMessage(taskId, 1));
      await vi.waitFor(() => expect(network.kinds).toContain("task.fulfill"));
      await sleep(20);
      expect((await getPromise(network, `${taskId}.inflight.0`))?.state).toBe("pending");
      unavailable = false;
      await network.send({ kind: "task.release", head: { corrId: "", version: "" }, data: { id: taskId, version: 2 } });
      await vi.waitFor(async () => expect((await getPromise(network, taskId))?.state).toBe("rejected"));
      expect(job).toHaveBeenCalledTimes(1);
      expect((await getPromise(network, taskId))?.value.headers?.["workflow:error"]).toBe("interrupted");
    } finally {
      await worker.stop();
    }
  });

  it("keeps prior interruption evidence until rejection commits", async () => {
    let beginFulfill!: () => void;
    let allowFulfill!: () => void;
    const fulfilling = new Promise<void>((resolve) => { beginFulfill = resolve; });
    const allowed = new Promise<void>((resolve) => { allowFulfill = resolve; });
    class HeldFulfillment extends SpyNetwork {
      override async send<D, R>(env: RequestEnvelope<D>) {
        if (env.kind === "task.fulfill") {
          beginFulfill();
          await allowed;
        }
        return super.send<D, R>(env);
      }
    }
    const network = new HeldFulfillment();
    await createPromise(network, "prior.inflight.0", { "workflow:marker": "inflight" });
    await setupTask(network, "prior", "job", "prior-pid", "prior");
    const job = vi.fn(async () => "charged");
    const worker = await startWorker(network, "prior", (w) => w.register("job", job, { idempotent: false }));
    try {
      network.publish("workers.prior", executeMessage("prior", 1));
      await fulfilling;
      expect((await getPromise(network, "prior.inflight.0"))?.state).toBe("pending");
    } finally {
      allowFulfill();
      await vi.waitFor(async () => expect((await getPromise(network, "prior"))?.state).toBe("rejected"));
      await worker.stop();
    }
    expect(job).not.toHaveBeenCalled();
  });

  it("keeps unsafe effect evidence after a later journal failure", async () => {
    const network = new SpyNetwork();
    await setupTask(network, "journal-failure", "job", "journal-failure-pid", "journal-failure");
    network.intercept((env) => {
      if (env.kind === "promise.create" && (env.data as { id: string }).id.includes(".version.")) {
        throw new NetworkError("offline");
      }
      if (env.kind === "task.release") {
        return { kind: env.kind, head: { corrId: "", status: 200, version: "" }, data: {} };
      }
      return undefined;
    });
    const charge = vi.fn();
    const worker = await startWorker(network, "journal-failure", (w) => w.register("job", function* (ctx: Context) {
      charge();
      return yield* ctx.version("after-charge", 1);
    } as never, { idempotent: false }));
    try {
      network.publish("workers.journal-failure", executeMessage("journal-failure", 1));
      await vi.waitFor(() => expect(network.kinds).toContain("task.release"));
      await sleep(20);
      expect(charge).toHaveBeenCalledTimes(1);
      expect((await getPromise(network, "journal-failure.inflight.0"))?.state).toBe("pending");
    } finally {
      await worker.stop();
    }
  });

  it("does not repeat an unsafe root effect after fixing a replay divergence", async () => {
    let releaseStarted!: () => void;
    const releasing = new Promise<void>((resolve) => { releaseStarted = resolve; });
    class HeldRelease extends SpyNetwork {
      captured: Uint8Array | undefined;
      override async subscribe(subject: string, handler: (raw: Uint8Array) => void) {
        let deliveries = 0;
        return super.subscribe(subject, (raw) => {
          if (++deliveries === 2) {
            this.captured = raw;
            releaseStarted();
          } else {
            handler(raw);
          }
        });
      }
    }
    const network = new HeldRelease();
    await setupTask(network, "divergent-payment", "job", "divergent-payment-pid", "divergent-payment");
    await createPromise(network, "divergent-payment.0", { "workflow:invoke": "charge" });
    await settlePromise(network, "divergent-payment.0", "resolved", defaultCodec.encode("paid"));
    const unsafeEffect = vi.fn();
    const worker = await startWorker(network, "divergent-payment", (w) => w.register("job", function* (ctx: Context) {
      unsafeEffect();
      return yield* ctx.step(refund, 1);
    } as never, { idempotent: false }));
    let replacement: typeof worker | undefined;
    try {
      network.publish("workers.divergent-payment", executeMessage("divergent-payment", 1));
      await releasing;
      await sleep(20);
      await worker.stop();
      replacement = await startWorker(network, "divergent-payment", (w) => w.register("job", function* (ctx: Context) {
        unsafeEffect();
        return yield* ctx.step(charge, 1);
      } as never, { idempotent: false }));
      network.publish("workers.divergent-payment", network.captured!);
      await vi.waitFor(async () => expect((await getPromise(network, "divergent-payment"))?.state).not.toBe("pending"));
      expect(unsafeEffect).toHaveBeenCalledTimes(1);
      expect((await getPromise(network, "divergent-payment"))?.value.headers?.["workflow:error"]).toBe("interrupted");
    } finally {
      await replacement?.stop();
    }
  });
});

describe("ctx.version", () => {
  function versioned(changeId: string, latest: number, seen: number[]): Workflow {
    return function* (ctx: Context) {
      const v: number = yield* ctx.version(changeId, latest);
      seen.push(v);
      yield* ctx.step(charge, v);
      return v;
    } as unknown as Workflow;
  }

  it("returns latest on a fresh run and persists the marker", async () => {
    const network = new SpyNetwork();
    const seen: number[] = [];
    const registry = registryWith({ wf: { fn: versioned("fraud", 2, seen) } });

    const result = await attempt(network, registry, "ver-1", "wf");

    expect(result).toEqual({ type: "done", value: 2 });
    const marker = await getPromise(network, "ver-1.version.fraud");
    expect(marker?.state).toBe("resolved");
    expect(marker?.tags["workflow:version"]).toBe("fraud");
    expect(defaultCodec.decode(marker!.value)).toBe(2);
  });

  it("does not consume a sequence number", async () => {
    const network = new SpyNetwork();
    const registry = registryWith({ wf: { fn: versioned("fraud", 1, []) } });

    await attempt(network, registry, "ver-2", "wf");

    expect((await getPromise(network, "ver-2.0"))?.tags["workflow:invoke"]).toBe("charge");
    expect(await getPromise(network, "ver-2.1")).toBeUndefined();
  });

  it("returns 0 for a run that went past the point under old code", async () => {
    const network = new SpyNetwork();
    const old = registryWith({
      wf: {
        fn: function* (ctx: Context) {
          yield* ctx.step(charge, 0);
          yield* ctx.sleep(60_000);
        },
      },
    });
    await attempt(network, old, "ver-3", "wf");

    const seen: number[] = [];
    const patched = registryWith({
      wf: {
        fn: function* (ctx: Context) {
          const v: number = yield* ctx.version("fraud", 1);
          seen.push(v);
          yield* ctx.step(charge, 0);
          yield* ctx.sleep(60_000);
        },
      },
    });
    await attempt(network, patched, "ver-3", "wf");

    expect(seen).toEqual([0]);
    expect(defaultCodec.decode((await getPromise(network, "ver-3.version.fraud"))!.value)).toBe(0);
  });

  it("returns latest when a run first reaches the point after earlier steps", async () => {
    const network = new SpyNetwork();
    const seen: number[] = [];
    const registry = registryWith({
      wf: {
        fn: function* (ctx: Context) {
          yield* ctx.step(charge, 0);
          seen.push(yield* ctx.version("fraud", 3));
        },
      },
    });

    await attempt(network, registry, "ver-4", "wf");

    expect(seen).toEqual([3]);
  });

  it("keeps the persisted answer when later code raises latest", async () => {
    const network = new SpyNetwork();
    const first: number[] = [];
    await attempt(network, registryWith({ wf: { fn: versioned("fraud", 1, first) } }), "ver-5", "wf");

    const second: number[] = [];
    await attempt(network, registryWith({ wf: { fn: versioned("fraud", 5, second) } }), "ver-5", "wf");

    expect(first).toEqual([1]);
    expect(second).toEqual([1]);
  });

  it("keeps a persisted 0 even when the journal grows", async () => {
    const network = new SpyNetwork();
    await createPromise(network, "ver-6", { "workflow:fn": "wf" });
    await createPromise(network, "ver-6.version.fraud", { "workflow:version": "fraud" });
    await settlePromise(network, "ver-6.version.fraud", "resolved", defaultCodec.encode(0));
    const seen: number[] = [];
    const registry = registryWith({ wf: { fn: versioned("fraud", 1, seen) } });

    await attempt(network, registry, "ver-6", "wf");

    expect(seen).toEqual([0]);
  });

  it("rejects a latest that is not a positive integer", async () => {
    const ctx = new Context({
      corrId: "ver-7",
      attempt: 0,
      network: new SpyNetwork(),
      codec: defaultCodec,
      pid: "p",
      ttl: 1,
      group: "g",
      registry: new FunctionRegistry(),
    });

    expect(() => ctx.version("x", 0).next()).toThrow(RangeError);
    expect(() => ctx.version("x", 1.5).next()).toThrow(RangeError);
  });
});

describe("replay debugger", () => {
  const checkout = (extra?: (ctx: Context) => Generator<never, void, unknown>) =>
    function* (ctx: Context, orderId: unknown) {
      const charged = yield* ctx.step(charge, orderId);
      if (extra) yield* extra(ctx);
      return charged;
    } as unknown as Workflow;

  async function liveRun(network: SpyNetwork, id: string) {
    const live = registryWith({ checkout: { fn: checkout() } });
    await runToSettlement(network, live, id, "checkout", [42]);
  }

  it("completes and matches the stored value", async () => {
    const network = new SpyNetwork();
    await liveRun(network, "rep-1");
    const writesBefore = network.kinds.length;

    const report = await replay({ network, registry: registryWith({ checkout: { fn: checkout() } }), rootId: "rep-1" });

    expect(report.outcome).toEqual({ type: "completed", value: { charged: 42 }, matchesStored: true });
    expect(report.fnName).toBe("checkout");
    expect(report.calls).toEqual([
      {
        seq: 0,
        childId: "rep-1.0",
        kind: "step",
        fnName: "charge",
        stored: { state: "resolved", value: { charged: 42 } },
      },
    ]);
    expect(new Set(network.kinds.slice(writesBefore))).toEqual(new Set(["promise.get"]));
  });

  it("reports a value that differs from the stored one", async () => {
    const network = new SpyNetwork();
    await liveRun(network, "rep-2");
    const patched = registryWith({
      checkout: {
        fn: function* (ctx: Context, orderId: unknown) {
          yield* ctx.step(charge, orderId);
          return "patched";
        },
      },
    });

    const report = await replay({ network, registry: patched, rootId: "rep-2" });

    expect(report.outcome).toEqual({ type: "completed", value: "patched", matchesStored: false });
  });

  it("reports a failure against the stored rejection", async () => {
    const network = new SpyNetwork();
    const failing = (message: string) =>
      registryWith({
        checkout: {
          fn: function* (ctx: Context, orderId: unknown) {
            yield* ctx.step(charge, orderId);
            throw new Error(message);
          },
        },
      });
    await runToSettlement(network, failing("declined"), "rep-3", "checkout", [1]);

    const same = await replay({ network, registry: failing("declined"), rootId: "rep-3" });
    const other = await replay({ network, registry: failing("other"), rootId: "rep-3" });

    expect(same.outcome).toMatchObject({ type: "failed", matchesStored: true });
    expect(other.outcome).toMatchObject({ type: "failed", matchesStored: false });
  });

  it("reports a divergence", async () => {
    const network = new SpyNetwork();
    await liveRun(network, "rep-4");
    const patched = registryWith({
      checkout: {
        fn: function* (ctx: Context, orderId: unknown) {
          return yield* ctx.step(refund, orderId);
        },
      },
    });

    const report = await replay({ network, registry: patched, rootId: "rep-4" });

    expect(report.outcome.type).toBe("diverged");
    const error = (report.outcome as Extract<ReplayOutcome, { type: "diverged" }>).error;
    expect(error).toBeInstanceOf(NondeterminismError);
    expect(error.childId).toBe("rep-4.0");
  });

  it("reports a new effect past the end of the journal", async () => {
    const network = new SpyNetwork();
    await liveRun(network, "rep-5");
    const patched = registryWith({
      checkout: {
        fn: function* (ctx: Context, orderId: unknown) {
          yield* ctx.step(charge, orderId);
          yield* ctx.step(refund, orderId);
          return "unreachable";
        },
      },
    });
    const before = (await getPromise(network, "rep-5.1"));

    const report = await replay({ network, registry: patched, rootId: "rep-5" });

    expect(before).toBeUndefined();
    expect(report.outcome).toEqual({ type: "new-effect", childId: "rep-5.1" });
    expect(report.calls.map((c) => [c.childId, c.stored.state])).toEqual([
      ["rep-5.0", "resolved"],
      ["rep-5.1", "absent"],
    ]);
    expect(await getPromise(network, "rep-5.1")).toBeUndefined();
  });

  it("reports the frontier at a pending child", async () => {
    const network = new SpyNetwork();
    const waiting = registryWith({
      checkout: {
        fn: function* (ctx: Context, orderId: unknown) {
          yield* ctx.step(charge, orderId);
          yield* ctx.sleep(60_000);
          return "done";
        },
      },
    });
    await runToSettlement(network, waiting, "rep-6", "checkout", [1]);
    const writesBefore = network.kinds.length;

    const report = await replay({ network, registry: waiting, rootId: "rep-6" });

    expect(report.outcome).toEqual({ type: "frontier", childId: "rep-6.1" });
    expect(report.calls.map((c) => [c.kind, c.stored.state])).toEqual([
      ["step", "resolved"],
      ["sleep", "pending"],
    ]);
    expect(new Set(network.kinds.slice(writesBefore))).toEqual(new Set(["promise.get"]));
  });

  it("decides versions without writing markers", async () => {
    const network = new SpyNetwork();
    await liveRun(network, "rep-7");
    const writesBefore = network.kinds.length;
    const patched = registryWith({
      checkout: {
        fn: function* (ctx: Context, orderId: unknown) {
          const v: number = yield* ctx.version("fraud", 1);
          const charged = yield* ctx.step(charge, orderId);
          return { v, charged };
        },
      },
    });

    const report = await replay({ network, registry: patched, rootId: "rep-7" });

    expect(report.outcome).toMatchObject({ type: "completed", value: { v: 0 } });
    expect(await getPromise(network, "rep-7.version.fraud")).toBeUndefined();
    expect(new Set(network.kinds.slice(writesBefore))).toEqual(new Set(["promise.get"]));
  });

  it("refuses an unregistered root function", async () => {
    const network = new SpyNetwork();
    await liveRun(network, "rep-8");

    await expect(replay({ network, registry: new FunctionRegistry(), rootId: "rep-8" })).rejects.toThrow(
      /no function registered/,
    );
  });
});

describe("version marker failures", () => {
  const registryFor = (seen: number[]) => {
    const fn = function* (ctx: Context) {
      const v: number = yield* ctx.version("fraud", 2);
      seen.push(v);
      return v;
    } as unknown as Workflow;
    return registryWith({ wf: { fn } });
  };

  for (const kind of ["promise.get", "promise.create", "promise.settle"] as const) {
    it(`surfaces a failed ${kind} as VersionMarkerError and never settles the root`, async () => {
      const network = new SpyNetwork();
      const seen: number[] = [];
      await createPromise(network, "vf-" + kind, { "workflow:fn": "wf" });
      network.intercept((env) => {
        const data = env.data as { id?: string };
        if (env.kind === kind && data.id === `vf-${kind}.version.fraud`) throw new NetworkError("server unavailable");
        return undefined;
      });

      await expect(attempt(network, registryFor(seen), "vf-" + kind, "wf")).rejects.toBeInstanceOf(VersionMarkerError);
      expect(seen).toEqual([]);
      expect((await getPromise(network, "vf-" + kind))?.state).toBe("pending");
    });
  }

  it("treats a missing marker as a miss, not an error", async () => {
    const network = new SpyNetwork();
    expect(await attempt(network, registryFor([]), "vf-miss", "wf")).toEqual({ type: "done", value: 2 });
  });

  it("resolves a pending marker with the version stored in its param", async () => {
    const network = new SpyNetwork();
    const seen: number[] = [];
    await createPromise(network, "vf-pending", { "workflow:fn": "wf" });
    await createPromise(network, "vf-pending.version.fraud", { "workflow:version": "fraud" }, defaultCodec.encode(1));

    expect(await attempt(network, registryFor(seen), "vf-pending", "wf")).toEqual({ type: "done", value: 1 });
    const marker = await getPromise(network, "vf-pending.version.fraud");
    expect(marker?.state).toBe("resolved");
    expect(defaultCodec.decode(marker!.value)).toBe(1);
  });

  it("releases the task instead of failing the function", async () => {
    const network = new SpyNetwork();
    const errors = vi.spyOn(console, "error").mockImplementation(() => undefined);
    const debug = vi.spyOn(console, "debug").mockImplementation(() => undefined);
    let releases = 0;
    network.intercept((env) => {
      if (env.kind === "promise.get" && (env.data as { id: string }).id === "vf-w.version.fraud") {
        throw new NetworkError("server unavailable");
      }
      if (env.kind === "task.release" && ++releases >= 3) {
        return { kind: "task.release", head: { corrId: "", status: 200, version: "" }, data: {} };
      }
      return undefined;
    });
    const worker = await startWorker(network, "vf-group", (w) => {
      w.register("wf", function* (ctx: Context) {
        return yield* ctx.version("fraud", 2);
      } as never);
    });
    await setupTask(network, "vf-w", "wf", "vf-group-pid", "vf-group");
    network.publish("workers.vf-group", executeMessage("vf-w", 1));
    await sleep(200);

    expect(releases).toBeGreaterThanOrEqual(1);
    expect((await getPromise(network, "vf-w"))?.state).toBe("pending");
    const failureLogs = [...errors.mock.calls, ...debug.mock.calls]
      .map((call) => call.join(" "))
      .join("\n");
    expect(failureLogs).toContain("vf-w.version.fraud");
    await worker.stop();
  });
});

describe("call identity", () => {
  it("prefers workflow:fn over workflow:target and ignores children with neither", async () => {
    const network = new SpyNetwork();
    await createPromise(network, "ci-1", { "workflow:fn": "wf" });
    await createPromise(network, "ci-1.0", { "workflow:target": "workers.g", "workflow:fn": "charge" });
    await createPromise(network, "ci-1.1", {});
    const registry = registryWith({
      charge: { fn: charge },
      wf: {
        fn: function* (ctx: Context) {
          yield* ctx.step(charge, 1);
          return "ok";
        } as never,
      },
    });
    expect(await attempt(network, registry, "ci-1", "wf")).toMatchObject({ type: "done" });
  });
});

describe("transient journal errors", () => {
  const noop = registryWith({
    wf: {
      fn: function* (ctx: Context) {
        return yield* ctx.step(charge, 1);
      } as never,
    },
  });

  it("raises JournalLoadError when a journal probe fails with anything but 404", async () => {
    const network = new SpyNetwork();
    await createPromise(network, "tj-1", { "workflow:fn": "wf" });
    network.intercept((env) => {
      if (env.kind === "promise.get" && (env.data as { id: string }).id === "tj-1.0") throw new Error("boom");
      return undefined;
    });
    const err = await attempt(network, noop, "tj-1", "wf").catch((e) => e);
    expect(err).toBeInstanceOf(JournalLoadError);
    expect(err).toBeInstanceOf(TransientError);
    expect((await getPromise(network, "tj-1"))?.state).toBe("pending");
  });

  it("counts a detached child as a journal position", async () => {
    const network = new SpyNetwork();
    const registry = registryWith({
      charge: { fn: charge },
      wf: {
        fn: function* (ctx: Context) {
          yield* ctx.detached("charge", 1);
          const v: number = yield* ctx.version("later", 3);
          yield* ctx.step(charge, 1);
          return v;
        } as never,
      },
    });
    await createPromise(network, "tj-2", { "workflow:fn": "wf" });
    await createPromise(network, "tj-2.d0", { "workflow:fn": "charge", "workflow:target": "nats://workers.tj" });
    await createPromise(network, "tj-2.1", { "workflow:fn": "charge" });
    expect(await attempt(network, registry, "tj-2", "wf")).toEqual({ type: "done", value: 0 });
  });

  for (const [op, tag] of [["promise.get", "get"], ["promise.create", "create"]] as const) {
    it(`releases the task when the in-flight marker ${op} fails`, async () => {
      const network = new SpyNetwork();
      const errors = vi.spyOn(console, "error").mockImplementation(() => undefined);
      const run = vi.fn(async () => "x");
      let releases = 0;
      let armed = false;
      network.intercept((env) => {
        if (env.kind === op && (env.data as { id: string }).id === `tj-w-${tag}.inflight.0`) throw new Error("boom");
        if (armed && env.kind === "task.release" && ++releases >= 1) {
          return { kind: "task.release", head: { corrId: "", status: 200, version: "" }, data: {} };
        }
        return undefined;
      });
      const worker = await startWorker(network, `tj-g-${tag}`, (w) => {
        w.register("job", run as never, { idempotent: false });
      });
      await setupTask(network, `tj-w-${tag}`, "job", `tj-g-${tag}-pid`, `tj-g-${tag}`);
      armed = true;
      network.publish(`workers.tj-g-${tag}`, executeMessage(`tj-w-${tag}`, 1));
      await sleep(200);

      expect(run).not.toHaveBeenCalled();
      expect(releases).toBeGreaterThanOrEqual(1);
      expect(network.kinds).not.toContain("task.fulfill");
      expect((await getPromise(network, `tj-w-${tag}`))?.state).toBe("pending");
      expect(errors.mock.calls.map((c) => c.join(" ")).join("\n")).toContain(`tj-w-${tag}.inflight.0`);
      await worker.stop();
    });
  }

  it("creates a version marker with the decided version as its param", async () => {
    const network = new SpyNetwork();
    const created: unknown[] = [];
    network.intercept((env) => {
      if (env.kind === "promise.create" && (env.data as { id: string }).id === "tj-3.version.v") {
        created.push((env.data as { param: unknown; timeoutAt: number }));
      }
      return undefined;
    });
    const registry = registryWith({
      wf: {
        fn: function* (ctx: Context) {
          return yield* ctx.version("v", 4);
        } as never,
      },
    });
    await attempt(network, registry, "tj-3", "wf");
    expect(created).toHaveLength(1);
    const data = created[0] as { param: unknown; timeoutAt: number };
    expect(defaultCodec.decode(data.param as never)).toBe(4);
    expect(data.timeoutAt).toBe(Number.MAX_SAFE_INTEGER);
  });
});

describe("batched journal recovery", () => {
  it("preserves an unrecognized reply from the legacy fallback", async () => {
    const network = new SpyNetwork();
    const malformed = new UnrecognizedReplyError({ kind: "promise.get", transport: "nats", reason: "malformed_body" });
    network.intercept(({ data }) => {
      if ((data as { journalLimit?: number }).journalLimit) throw { status: 400 };
      throw malformed;
    });
    await expect(loadJournal("root", network, new Map())).rejects.toBe(malformed);
    expect(network.kinds).toEqual(["promise.get", "promise.get"]);
  });

  it.each([
    { journalTail: null }, { journalTail: {} }, { journalTail: [null] },
    { journalTail: [{ id: "root.1", state: "pending" }, null] },
    { journalTail: [{ id: "other.1", state: "pending" }] },
  ])("rejects malformed pages before caching the first record: %j", async ({ journalTail }) => {
    const network = new SpyNetwork();
    const promise = await createPromise(network, "root.0", {});
    network.intercept(({ kind, head, data }) => (data as { id: string }).id === promise.id
      ? { kind, head: { ...head, status: 200 }, data: { promise, journalTail, journalComplete: true } }
      : undefined);
    const cache = new Map();
    await expect(loadJournal("root", network, cache)).rejects.toThrow(JournalLoadError);
    expect(cache.size).toBe(0);
  });

  it("keeps an interrupted non-idempotent step fenced when the broker reply lost its tail", async () => {
    const network = new SpyNetwork();
    await createPromise(network, "trimmed", { "workflow:fn": "wf" });
    await createPromise(network, "trimmed.0", { "workflow:invoke": "quote" });
    await settlePromise(network, "trimmed.0", "resolved", defaultCodec.encode(25));
    await createPromise(network, "trimmed.1", { "workflow:invoke": "pay" });
    const first = await getPromise(network, "trimmed.0");
    network.intercept(env => {
      if (env.kind === "promise.get" && (env.data as { id: string }).id === "trimmed.0") {
        return {
          kind: "promise.get", head: { status: 200, corrId: "", version: "" },
          data: { promise: first, journalComplete: true },
        };
      }
      return undefined;
    });
    const pay = vi.fn(async () => "paid");
    const registry = registryWith({
      quote: { fn: async () => 25 },
      pay: { fn: pay, idempotent: false },
      wf: {
        fn: function* (ctx: Context) {
          yield* ctx.step(function quote() {});
          try {
            return yield* ctx.step(function pay() {});
          } catch (error) {
            return error;
          }
        },
      },
    });

    const result = await attempt(network, registry, "trimmed", "wf");
    expect(pay).not.toHaveBeenCalled();
    expect(result).toMatchObject({ type: "done", value: expect.any(InterruptedError) });
    expect((await getPromise(network, "trimmed.1"))?.state).toBe("rejected");
  });

  it("uses a journal page and preserves detached child IDs", async () => {
    class PageNetwork extends SpyNetwork {
      pageRequests = 0;

      override async send<D, R>(env: RequestEnvelope<D>) {
        if (env.kind !== "promise.get" || !(env.data as { journalLimit?: number }).journalLimit) {
          return super.send<D, R>(env);
        }
        this.pageRequests += 1;
        const id = (env.data as { id: string }).id;
        const first = await super.send<{ id: string }, { promise: import("../src/wire.js").DurablePromise }>({
          ...env,
          data: { id },
        });
        const journalTail: import("../src/wire.js").DurablePromise[] = [];
        for (const childId of ["paged.1", "paged.d2", "paged.3"]) {
          try {
            journalTail.push((await super.send<{ id: string }, typeof first.data>({
              kind: "promise.get",
              head: { corrId: "", version: "" },
              data: { id: childId },
            })).data.promise);
          } catch {
            break;
          }
        }
        return {
          ...first,
          data: { ...first.data, journalTail, journalComplete: true },
        } as unknown as import("../src/wire.js").ResponseEnvelope<R>;
      }
    }

    const network = new PageNetwork();
    for (const id of ["paged.0", "paged.1", "paged.d2", "paged.3"]) {
      await createPromise(network, id, { "workflow:fn": "charge" });
    }
    const cache = new Map<string, import("../src/wire.js").DurablePromise>();
    const journal = await loadJournal("paged", network, cache);
    expect(journal.length).toBe(4);
    expect([...journal.ids]).toEqual(["paged.0", "paged.1", "paged.d2", "paged.3"]);
    expect(network.pageRequests).toBe(1);
  });
});

describe("infrastructure failures during a call", () => {
  const failCreate = (network: SpyNetwork, id: string) =>
    network.intercept((env) => {
      if (env.kind === "promise.create" && (env.data as { id: string }).id === id) throw new NetworkError("server unavailable");
      return undefined;
    });

  it("raises InfrastructureError, a transient error, when a call cannot be created", async () => {
    const network = new SpyNetwork();
    failCreate(network, "if-1.0");
    const registry = registryWith({
      charge: { fn: charge },
      wf: { fn: function* (ctx: Context) { return yield* ctx.step(charge, 1); } as never },
    });
    await createPromise(network, "if-1", { "workflow:fn": "wf" });
    const err = await attempt(network, registry, "if-1", "wf").catch((e) => e);
    expect(err).toBeInstanceOf(InfrastructureError);
    expect(err).toBeInstanceOf(TransientError);
    expect((await getPromise(network, "if-1"))?.state).toBe("pending");
  });

  it("does not let the function swallow the failure and return early", async () => {
    const network = new SpyNetwork();
    failCreate(network, "if-2.0");
    const registry = registryWith({
      charge: { fn: charge },
      wf: {
        fn: function* (ctx: Context) {
          try {
            return yield* ctx.step(charge, 1);
          } catch {
            return "early";
          }
        } as never,
      },
    });
    await createPromise(network, "if-2", { "workflow:fn": "wf" });
    const err = await attempt(network, registry, "if-2", "wf").catch((e) => e);
    expect(err).toBeInstanceOf(InfrastructureError);
  });

  it("releases the task without settling it or consuming a retry", async () => {
    const network = new SpyNetwork();
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    const warnings = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    let releases = 0;
    network.intercept((env) => {
      if (env.kind === "promise.create" && (env.data as { id: string }).id === "if-3.0") throw new NetworkError("server unavailable");
      if (env.kind === "task.release" && ++releases >= 3) {
        return { kind: "task.release", head: { corrId: "", status: 200, version: "" }, data: {} };
      }
      return undefined;
    });
    const worker = await startWorker(network, "if-group", (w) => {
      w.register("charge", charge as never);
      w.register("wf", function* (ctx: Context) {
        return yield* ctx.step(charge, 1);
      } as never, { retry: new Never() });
    });
    await setupTask(network, "if-3", "wf", "if-group-pid", "if-group");
    network.publish("workers.if-group", executeMessage("if-3", 1));
    await sleep(200);

    expect(releases).toBeGreaterThanOrEqual(1);
    expect(network.kinds).not.toContain("task.fulfill");
    expect((await getPromise(network, "if-3"))?.state).toBe("pending");
    expect(warnings.mock.calls.map((c) => c.join(" ")).join("\n")).not.toContain("attempt");
    await worker.stop();
  });
});
