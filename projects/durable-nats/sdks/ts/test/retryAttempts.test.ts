import { afterEach, describe, expect, it, vi } from "vitest";
import { Client } from "../src/client.js";
import { defaultCodec } from "../src/codec.js";
import { Context } from "../src/context.js";
import { runCoroutine, type Effect } from "../src/coroutine.js";
import { NondeterminismError } from "../src/errors.js";
import { LocalNetwork } from "../src/network.js";
import { FunctionRegistry } from "../src/registry.js";
import { Constant } from "../src/retry.js";
import { Worker } from "../src/worker.js";
import type { RequestEnvelope, ResponseEnvelope } from "../src/wire.js";
import {
  SpyNetwork,
  createPromise,
  executeMessage,
  getPromise,
  setupTask,
} from "./helpers/replayHarness.js";

const WAIT_ID = "retry-approval";

function statusError(status: number): Error {
  return Object.assign(new Error(`status ${status}`), { status });
}

async function createExternalWait(network: LocalNetwork, id: string): Promise<void> {
  await network.send({
    kind: "promise.create",
    head: { corrId: "", version: "" },
    data: {
      id,
      timeoutAt: Number.MAX_SAFE_INTEGER,
      param: { headers: {}, data: "" },
      tags: { "workflow:external": "true" },
    },
  });
}

async function settleExternalWait(network: LocalNetwork, id: string, value: string): Promise<void> {
  await network.send({
    kind: "promise.settle",
    head: { corrId: "", version: "" },
    data: { id, state: "resolved", value: defaultCodec.encode(value) },
  });
}

class SettleBeforeSuspendNetwork extends LocalNetwork {
  private armed = true;

  constructor(private readonly waitId: string) {
    super();
  }

  override async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    if (env.kind === "task.suspend" && this.armed) {
      this.armed = false;
      await settleExternalWait(this, this.waitId, "approved");
    }
    return super.send(env);
  }
}

class LoseReleaseNetwork extends SpyNetwork {
  releaseAttempts = 0;
  armed = false;

  override async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    if (env.kind === "task.release" && this.armed) {
      this.releaseAttempts++;
      throw statusError(409);
    }
    return super.send(env);
  }
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe("application retry attempts", () => {
  it("uses the worker-local counter, applies delays, and rejects after maxAttempts executions", async () => {
    const network = new LocalNetwork();
    const group = "retry-attempt-terminal";
    const pid = "retry-attempt-pid";
    const taskId = "retry-permanent";
    const seen: Array<[number, number, number]> = [];
    const callsAt: number[] = [];

    const worker = Worker.createLocal(network, group, pid, { ttl: 2_000 });
    worker.register(
      "alwaysFails",
      async (ctx) => {
        seen.push([ctx.retryAttempt, ctx.attempt, worker.retryAttempt(taskId)]);
        callsAt.push(Date.now());
        throw new Error("permanent boom");
      },
      { retry: new Constant({ maxAttempts: 3, delayMs: 40 }) },
    );

    await worker.start();
    await setupTask(network, taskId, "alwaysFails", pid, group);
    network.publish(`workers.${group}`, executeMessage(taskId, 1));

    await vi.waitFor(async () => {
      expect((await getPromise(network, taskId))?.state).toBe("rejected");
    }, { timeout: 3_000, interval: 10 });

    expect(seen).toEqual([[0, 0, 0], [1, 1, 1], [2, 2, 2]]);
    expect(callsAt).toHaveLength(3);
    expect(callsAt[1]! - callsAt[0]!).toBeGreaterThanOrEqual(30);
    expect(callsAt[2]! - callsAt[1]!).toBeGreaterThanOrEqual(30);
    expect(worker.retryAttempt(taskId)).toBe(0);

    const root = await getPromise(network, taskId);
    expect(root?.value.headers?.error).toContain("permanent boom");
    await worker.stop();
  });

  it("does not charge a transport failure while settling the task", async () => {
    class FailFirstSettle extends SpyNetwork {
      private fail = true;

      override async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
        if (env.kind === "task.fulfill" && this.fail) {
          this.fail = false;
          throw statusError(503);
        }
        return super.send(env);
      }
    }

    const network = new FailFirstSettle();
    const group = "retry-attempt-settle";
    const pid = "retry-settle-pid";
    const taskId = "retry-settle";
    const seen: number[] = [];
    const worker = Worker.createLocal(network, group, pid, { ttl: 2_000 });

    worker.register(
      "ok",
      async (ctx) => {
        seen.push(ctx.retryAttempt);
        return "done";
      },
      { retry: new Constant({ maxAttempts: 1, delayMs: 0 }) },
    );

    await worker.start();
    await setupTask(network, taskId, "ok", pid, group);
    network.publish(`workers.${group}`, executeMessage(taskId, 1));

    await vi.waitFor(async () => {
      expect((await getPromise(network, taskId))?.state).toBe("resolved");
    }, { timeout: 2_000, interval: 10 });

    expect(seen).toEqual([0, 0]);
    expect(worker.retryAttempt(taskId)).toBe(0);
    expect(defaultCodec.decode((await getPromise(network, taskId))!.value)).toBe("done");
    await worker.stop();
  });

  it("does not charge a transport failure while suspending and resumes later", async () => {
    const network = new SpyNetwork();
    let failSuspend = true;
    network.intercept((env) => {
      if (env.kind === "task.suspend" && failSuspend) {
        failSuspend = false;
        throw statusError(503);
      }
      return undefined;
    });

    const group = "retry-attempt-suspend";
    const pid = "retry-suspend-pid";
    const taskId = "retry-suspend";
    const seen: number[] = [];
    const worker = Worker.createLocal(network, group, pid, { ttl: 2_000 });

    worker.register("approval", function* (ctx) {
      seen.push(ctx.retryAttempt);
      return yield* ctx.external<string>(WAIT_ID);
    });

    await worker.start();
    await createExternalWait(network, WAIT_ID);
    await setupTask(network, taskId, "approval", pid, group);
    network.publish(`workers.${group}`, executeMessage(taskId, 1));

    await vi.waitFor(() => {
      expect(network.kinds.filter((kind) => kind === "task.suspend")).toHaveLength(2);
    }, { timeout: 2_000, interval: 10 });

    expect(seen).toEqual([0, 0]);
    expect(worker.retryAttempt(taskId)).toBe(0);

    await settleExternalWait(network, WAIT_ID, "approved");
    await vi.waitFor(async () => {
      expect((await getPromise(network, taskId))?.state).toBe("resolved");
    }, { timeout: 2_000, interval: 10 });

    expect(seen).toEqual([0, 0, 0]);
    expect(defaultCodec.decode((await getPromise(network, taskId))!.value)).toBe("approved");
    expect(worker.retryAttempt(taskId)).toBe(0);
    await worker.stop();
  });

  it("resumes immediately when suspend reports an already-settled wait", async () => {
    const network = new SettleBeforeSuspendNetwork(WAIT_ID);
    const group = "retry-attempt-resume-now";
    const pid = "retry-resume-now-pid";
    const taskId = "retry-resume-now";
    const seen: number[] = [];
    const worker = Worker.createLocal(network, group, pid, { ttl: 2_000 });

    worker.register("approval", function* (ctx) {
      seen.push(ctx.retryAttempt);
      return yield* ctx.external<string>(WAIT_ID);
    });

    await worker.start();
    await createExternalWait(network, WAIT_ID);
    await setupTask(network, taskId, "approval", pid, group);
    network.publish(`workers.${group}`, executeMessage(taskId, 1));

    await vi.waitFor(async () => {
      expect((await getPromise(network, taskId))?.state).toBe("resolved");
    }, { timeout: 1_000, interval: 10 });

    expect(seen).toEqual([0, 0]);
    expect(defaultCodec.decode((await getPromise(network, taskId))!.value)).toBe("approved");
    expect(worker.retryAttempt(taskId)).toBe(0);
    await worker.stop();
  });

  it("does not charge a heartbeat transport failure", async () => {
    class FailingHeartbeatNetwork extends SpyNetwork {
      override async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
        if (env.kind === "task.heartbeat") throw statusError(503);
        return super.send(env);
      }
    }

    const network = new FailingHeartbeatNetwork();
    let heartbeats = 0;
    const originalSend = network.send.bind(network);
    network.send = async <D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> => {
      if (env.kind === "task.heartbeat") heartbeats++;
      return originalSend(env);
    };
    const group = "retry-attempt-heartbeat";
    const pid = "retry-heartbeat-pid";
    const taskId = "retry-heartbeat";
    const seen: number[] = [];
    const countsAfterWait: number[] = [];
    const worker = Worker.createLocal(network, group, pid, { ttl: 1_000 });

    worker.register("slow", async (ctx) => {
      seen.push(ctx.retryAttempt);
      await new Promise((resolve) => setTimeout(resolve, 1_200));
      countsAfterWait.push(worker.retryAttempt(taskId));
      return "done";
    });

    await worker.start();
    await setupTask(network, taskId, "slow", pid, group);
    network.publish(`workers.${group}`, executeMessage(taskId, 1));

    await vi.waitFor(async () => {
      expect((await getPromise(network, taskId))?.state).toBe("resolved");
    }, { timeout: 3_000, interval: 20 });

    expect(heartbeats).toBeGreaterThan(0);
    expect(seen).toEqual([0]);
    expect(countsAfterWait).toEqual([0]);
    expect(worker.retryAttempt(taskId)).toBe(0);
    await worker.stop();
  });

  it("clears the local budget when a lease conflict abandons the task", async () => {
    const network = new LoseReleaseNetwork();
    const group = "retry-attempt-lease";
    const pid = "retry-lease-pid";
    const taskId = "retry-lease";
    let calls = 0;
    const worker = Worker.createLocal(network, group, pid, { ttl: 2_000 });

    worker.register(
      "fails",
      async () => {
        calls++;
        throw new Error("boom");
      },
      { retry: new Constant({ maxAttempts: 3, delayMs: 0 }) },
    );

    await worker.start();
    await setupTask(network, taskId, "fails", pid, group);
    network.armed = true;
    network.publish(`workers.${group}`, executeMessage(taskId, 1));

    await vi.waitFor(() => {
      expect(network.releaseAttempts).toBeGreaterThan(0);
    }, { timeout: 1_000, interval: 10 });

    expect(calls).toBe(1);
    expect(worker.retryAttempt(taskId)).toBe(0);
    await worker.stop();
  });

  it("clears the local budget when the task disappears before reacquisition", async () => {
    class MissingAfterRelease extends SpyNetwork {
      armed = false;
      failedAcquire = false;

      override async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
        if (env.kind === "task.acquire" && this.armed) {
          this.armed = false;
          this.failedAcquire = true;
          throw statusError(404);
        }
        return super.send(env);
      }
    }

    const network = new MissingAfterRelease();
    const group = "retry-attempt-missing";
    const pid = "retry-missing-pid";
    const taskId = "retry-missing";
    const worker = Worker.createLocal(network, group, pid, { ttl: 2_000 });

    worker.register(
      "fails",
      async () => {
        network.armed = true;
        throw new Error("boom");
      },
      { retry: new Constant({ maxAttempts: 3, delayMs: 0 }) },
    );

    await setupTask(network, taskId, "fails", pid, group);
    await worker.start();
    network.publish(`workers.${group}`, executeMessage(taskId, 1));

    await vi.waitFor(() => {
      expect(network.failedAcquire).toBe(true);
    }, { timeout: 1_000, interval: 10 });

    expect(worker.retryAttempt(taskId)).toBe(0);
    await worker.stop();
  });

  it("clears the local budget when an interrupted non-idempotent task is rejected", async () => {
    const network = new LocalNetwork();
    const group = "retry-attempt-interrupted";
    const pid = "retry-interrupted-pid";
    const taskId = "retry-interrupted";
    let calls = 0;
    const worker = Worker.createLocal(network, group, pid, { ttl: 2_000 });

    worker.register("job", async () => {
      calls++;
      throw new Error("boom");
    }, {
      idempotent: false,
      retry: new Constant({ maxAttempts: 3, delayMs: 100 }),
    });

    await worker.start();
    await setupTask(network, taskId, "job", pid, group);
    network.publish(`workers.${group}`, executeMessage(taskId, 1));

    await vi.waitFor(() => {
      expect(worker.retryAttempt(taskId)).toBe(1);
    }, { timeout: 1_000, interval: 5 });
    await worker.stop();

    await createPromise(network, `${taskId}.inflight.1`, { "workflow:marker": "inflight" });
    await worker.start();
    network.publish(`workers.${group}`, executeMessage(taskId, 2));

    await vi.waitFor(async () => {
      expect((await getPromise(network, taskId))?.state).toBe("rejected");
    }, { timeout: 1_000, interval: 10 });

    expect(calls).toBe(1);
    expect(worker.retryAttempt(taskId)).toBe(0);
    await worker.stop();
  });

  it("does not charge replay divergence", async () => {
    const network = new SpyNetwork();
    let releases = 0;
    let armed = false;
    network.intercept((env) => {
      if (env.kind !== "task.release") return undefined;
      if (armed) {
        releases++;
        return { kind: env.kind, head: { corrId: "", status: 200, version: "" }, data: {} };
      }
      return undefined;
    });

    const group = "retry-attempt-divergence";
    const pid = "retry-divergence-pid";
    const taskId = "retry-divergence";
    const worker = Worker.createLocal(network, group, pid, { ttl: 2_000 });
    const refund = async (_ctx: Context, amount: unknown) => ({ refunded: amount });

    worker.register("wf", function* (ctx) {
      return yield* ctx.step(refund, 1);
    }, { retry: new Constant({ maxAttempts: 3, delayMs: 0 }) });

    await setupTask(network, taskId, "wf", pid, group);
    await createPromise(network, `${taskId}.0`, { "workflow:fn": "charge", "workflow:invoke": "charge" });
    await worker.start();
    armed = true;
    network.publish(`workers.${group}`, executeMessage(taskId, 1));

    await vi.waitFor(() => {
      expect(releases).toBeGreaterThan(0);
    }, { timeout: 1_000, interval: 10 });

    expect(worker.retryAttempt(taskId)).toBe(0);
    expect((await getPromise(network, taskId))?.state).toBe("pending");
    await worker.stop();
  });

  it("starts a replacement worker with a fresh full budget", async () => {
    const network = new LocalNetwork();
    const group = "retry-attempt-replacement";
    const pid = "retry-replacement-pid";
    const taskId = "retry-replacement";
    const seenOne: number[] = [];
    const seenTwo: number[] = [];
    const retry = new Constant({ maxAttempts: 3, delayMs: 100 });

    const first = Worker.createLocal(network, group, pid, { ttl: 2_000 });
    first.register("flaky", async (ctx) => {
      seenOne.push(ctx.retryAttempt);
      throw new Error("boom");
    }, { retry });

    await first.start();
    await setupTask(network, taskId, "flaky", pid, group);
    network.publish(`workers.${group}`, executeMessage(taskId, 1));

    await vi.waitFor(() => {
      expect(seenOne).toEqual([0, 1]);
      expect(first.retryAttempt(taskId)).toBe(2);
    }, { timeout: 2_000, interval: 5 });
    await first.stop();
    expect(first.retryAttempt(taskId)).toBe(2);

    const second = Worker.createLocal(network, group, "retry-replacement-pid-2", { ttl: 2_000 });
    second.register("flaky", async (ctx) => {
      const attempt = ctx.retryAttempt;
      seenTwo.push(attempt);
      if (attempt < 2) throw new Error("boom");
      return "done";
    }, { retry });

    await second.start();
    network.publish(`workers.${group}`, executeMessage(taskId, 3));

    await vi.waitFor(async () => {
      expect((await getPromise(network, taskId))?.state).toBe("resolved");
    }, { timeout: 3_000, interval: 10 });

    expect(seenTwo).toEqual([0, 1, 2]);
    expect(second.retryAttempt(taskId)).toBe(0);
    await second.stop();
  });

  it("exposes the local Client attempt counter on every attempt", async () => {
    const client = Client.local({ group: "retry-attempt-local" });
    const seen: number[] = [];
    client.register("flaky", function* (ctx) {
      seen.push(ctx.retryAttempt);
      if (seen.length < 3) throw new Error("boom");
      return "done";
    }, { retry: new Constant({ maxAttempts: 3, delayMs: 0 }) });

    const handle = await client.workflows.start("retry-local", "flaky", []);
    await expect(handle.result()).resolves.toBe("done");
    expect(seen).toEqual([0, 1, 2]);
    await client.close();
  });

  it("exposes the local Client attempt counter to a plain async function", async () => {
    const client = Client.local({ group: "retry-attempt-local-async" });
    const seen: number[] = [];
    client.register("flakyAsync", async (ctx: Context) => {
      seen.push(ctx.retryAttempt);
      if (seen.length < 3) throw new Error("boom");
      return "done";
    }, { retry: new Constant({ maxAttempts: 3, delayMs: 0 }) });

    const handle = await client.workflows.start("retry-local-async", "flakyAsync", []);
    await expect(handle.result()).resolves.toBe("done");
    expect(seen).toEqual([0, 1, 2]);
    await client.close();
  });

  it("exposes a local child's own retry counter without charging its parent", async () => {
    const network = new LocalNetwork();
    const group = "retry-attempt-child";
    const pid = "retry-child-pid";
    const taskId = "retry-child-parent";
    const childSeen: number[] = [];
    const parentSeen: number[] = [];
    const worker = Worker.createLocal(network, group, pid, { ttl: 2_000 });

    const child = async (ctx: Context) => {
      childSeen.push(ctx.retryAttempt);
      if (childSeen.length < 3) throw new Error("child boom");
      return "child done";
    };

    worker.register("child", child, {
      retry: new Constant({ maxAttempts: 3, delayMs: 0 }),
    });
    worker.register("parent", function* (ctx) {
      parentSeen.push(ctx.retryAttempt);
      const result: string = yield* ctx.step(child);
      return result;
    });

    await worker.start();
    await setupTask(network, taskId, "parent", pid, group);
    network.publish(`workers.${group}`, executeMessage(taskId, 1));

    await vi.waitFor(async () => {
      expect((await getPromise(network, taskId))?.state).toBe("resolved");
    }, { timeout: 2_000, interval: 10 });

    expect(childSeen).toEqual([0, 1, 2]);
    expect(parentSeen).toEqual([0]);
    expect(defaultCodec.decode((await getPromise(network, taskId))!.value)).toBe("child done");
    await worker.stop();
  });
});

describe("retry attempt replay safety", () => {
  it("reports a step changed by a branch on the attempt counter", async () => {
    const network = new LocalNetwork();
    const registry = new FunctionRegistry();
    const charge = async (_ctx: Context, amount: unknown) => ({ charged: amount });
    const refund = async (_ctx: Context, amount: unknown) => ({ refunded: amount });
    registry.register("charge", charge);
    registry.register("refund", refund);
    registry.register("wf", function* (ctx: Context): Generator<Effect, unknown, unknown> {
      const fn = ctx.retryAttempt === 0 ? charge : refund;
      return yield* ctx.step(fn, 1);
    });

    async function run(attempt: number) {
      const rootId = "retry-branch";
      if (!(await getPromise(network, rootId))) {
        await createPromise(network, rootId, { "workflow:fn": "wf", "workflow:invoke": "wf" });
      }
      const ctx = new Context({
        corrId: rootId,
        attempt,
        retryAttempt: attempt,
        network,
        codec: defaultCodec,
        pid: "test",
        ttl: 30_000,
        group: "test",
        registry,
      });
      const fn = registry.get("wf")!.fn as (ctx: Context) => Generator<Effect, unknown, unknown>;
      return runCoroutine(rootId, fn(ctx), {
        network,
        codec: defaultCodec,
        pid: "test",
        ttl: 30_000,
        group: "test",
        registry,
      });
    }

    await expect(run(0)).resolves.toEqual({ type: "done", value: { charged: 1 } });
    const error = await run(1).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(NondeterminismError);
    expect((error as NondeterminismError).expected).toEqual({ kind: "function", name: "charge" });
    expect((error as NondeterminismError).found).toEqual({ kind: "function", name: "refund" });
  });
});
