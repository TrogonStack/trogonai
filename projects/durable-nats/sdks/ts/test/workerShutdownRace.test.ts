import { afterEach, describe, expect, it, vi } from "vitest";
import { defaultCodec } from "../src/codec.js";
import type { Network, NetworkRequestOptions } from "../src/network.js";
import { LocalNetwork } from "../src/network.js";
import { Worker } from "../src/worker.js";
import type { RequestEnvelope, ResponseEnvelope, Task } from "../src/wire.js";

const HEAD = { corrId: "", version: "" };
const GROUP = "shutdown-race";
const SUBJECT = `workers.${GROUP}`;

function deferred<T = void>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((complete) => {
    resolve = complete;
  });
  return { promise, resolve };
}

function executeMessage(id: string, version: number): Uint8Array {
  return new TextEncoder().encode(JSON.stringify({
    kind: "execute",
    head: { serverUrl: "" },
    data: { task: { id, version } },
  }));
}

function flushEventLoop(): Promise<void> {
  return new Promise((resolve) => setImmediate(resolve));
}

class ControlledNetwork implements Network {
  private readonly inner: LocalNetwork;
  private readonly subscriptions = new Map<string, Set<(raw: Uint8Array) => void>>();

  constructor(inner = new LocalNetwork()) {
    this.inner = inner;
  }

  send<D, R>(
    env: RequestEnvelope<D>,
    _options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>> {
    return this.inner.send<D, R>(env);
  }

  async subscribe(subject: string, cb: (raw: Uint8Array) => void): Promise<() => void> {
    const unsubscribe = await this.inner.subscribe(subject, cb);
    const callbacks = this.subscriptions.get(subject) ?? new Set<(raw: Uint8Array) => void>();
    callbacks.add(cb);
    this.subscriptions.set(subject, callbacks);
    let active = true;
    return () => {
      if (!active) return;
      active = false;
      callbacks.delete(cb);
      if (callbacks.size === 0) this.subscriptions.delete(subject);
      unsubscribe();
    };
  }

  publish(subject: string, data: Uint8Array): Promise<void> {
    return this.inner.publish(subject, data);
  }

  close(): Promise<void> {
    return this.inner.close();
  }

  callback(subject: string): (raw: Uint8Array) => void {
    const callback = [...(this.subscriptions.get(subject) ?? [])][0];
    if (!callback) throw new Error(`no subscription for ${subject}`);
    return callback;
  }

  subscriptionCount(subject: string): number {
    return this.subscriptions.get(subject)?.size ?? 0;
  }

  deliver(subject: string, raw: Uint8Array): void {
    for (const callback of [...(this.subscriptions.get(subject) ?? [])]) {
      callback(raw);
    }
  }
}

class GatedSubscribeNetwork extends ControlledNetwork {
  readonly subscribeStarted = deferred();
  readonly finishSubscribe = deferred();

  override async subscribe(
    subject: string,
    cb: (raw: Uint8Array) => void,
  ): Promise<() => void> {
    this.subscribeStarted.resolve();
    await this.finishSubscribe.promise;
    return super.subscribe(subject, cb);
  }
}

class HeartbeatNetwork extends ControlledNetwork {
  readonly heartbeatStarted = deferred();
  readonly finishHeartbeat = deferred();
  readonly fulfilled = deferred();
  readonly events: string[] = [];
  heartbeatSends = 0;

  constructor(private readonly failHeartbeat: boolean) {
    super();
  }

  override async send<D, R>(
    env: RequestEnvelope<D>,
    options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>> {
    if (env.kind === "task.heartbeat") {
      this.heartbeatSends++;
      this.heartbeatStarted.resolve();
      await this.finishHeartbeat.promise;
      if (this.failHeartbeat) {
        this.events.push("heartbeat-finished");
        throw new Error("heartbeat response lost");
      }
      const response = await super.send<D, R>(env, options);
      this.events.push("heartbeat-finished");
      return response;
    }

    const response = await super.send<D, R>(env, options);
    if (env.kind === "task.fulfill") {
      this.events.push("fulfilled");
      this.fulfilled.resolve();
    }
    return response;
  }
}

async function createReleasedTask(
  network: Network,
  id: string,
  functionName: string,
  group = GROUP,
): Promise<void> {
  const action = {
    kind: "promise.create",
    head: HEAD,
    data: {
      id,
      timeoutAt: Date.now() + 60_000,
      param: defaultCodec.encode([]),
      tags: {
        "workflow:fn": functionName,
        "workflow:target": `workers.${group}`,
      },
    },
  };
  const response = await network.send<unknown, { task: { version: number } }>({
    kind: "task.create",
    head: HEAD,
    data: { pid: "creator", ttl: 30_000, action },
  });
  await network.send({
    kind: "task.release",
    head: HEAD,
    data: { id, version: response.data.task.version },
  });
}

async function promiseState(network: Network, id: string): Promise<string> {
  const response = await network.send<{ id: string }, { promise: { state: string } }>({
    kind: "promise.get",
    head: HEAD,
    data: { id },
  });
  return response.data.promise.state;
}

afterEach(() => {
  vi.useRealTimers();
});

describe("worker shutdown races", () => {
  it("settles a delivery admitted before stop before stop succeeds", async () => {
    const network = new ControlledNetwork();
    const worker = Worker.createLocal(network, GROUP, "worker-a");
    const entered = deferred();
    const release = deferred();
    worker.register("slow", async () => {
      entered.resolve();
      await release.promise;
      return "done";
    });
    await createReleasedTask(network, "admitted-before-stop", "slow");
    await worker.start();

    network.deliver(SUBJECT, executeMessage("admitted-before-stop", 1));
    await entered.promise;
    const stopping = worker.stop({ timeoutMs: 1_000 });
    let stopped = false;
    void stopping.then(() => {
      stopped = true;
    });

    await flushEventLoop();
    expect(stopped).toBe(false);
    release.resolve();

    await expect(stopping).resolves.toEqual({ outcome: "drained" });
    await expect(promiseState(network, "admitted-before-stop")).resolves.toBe("resolved");
  });

  it("leaves a delivery that arrives after stop begins unacquired and runnable elsewhere", async () => {
    const network = new ControlledNetwork();
    const worker = Worker.createLocal(network, GROUP, "worker-a");
    let firstWorkerRuns = 0;
    worker.register("tracked", async () => {
      firstWorkerRuns++;
      return "first";
    });
    await createReleasedTask(network, "after-stop", "tracked");
    await worker.start();
    const buffered = network.callback(SUBJECT);

    const stopping = worker.stop({ timeoutMs: 1_000 });
    buffered(executeMessage("after-stop", 1));
    await flushEventLoop();

    await expect(stopping).resolves.toEqual({ outcome: "drained" });
    expect(firstWorkerRuns).toBe(0);
    await expect(promiseState(network, "after-stop")).resolves.toBe("pending");

    const second = Worker.createLocal(network, GROUP, "worker-b");
    let secondWorkerRuns = 0;
    const secondEntered = deferred();
    second.register("tracked", async () => {
      secondWorkerRuns++;
      secondEntered.resolve();
      return "second";
    });
    await second.start();
    network.deliver(SUBJECT, executeMessage("after-stop", 1));
    await secondEntered.promise;
    await expect.poll(() => promiseState(network, "after-stop")).toBe("resolved");
    await second.stop({ timeoutMs: 1_000 });

    expect(secondWorkerRuns).toBe(1);
  });

  it("cancels a delivery waiting for a concurrency slot when stop begins", async () => {
    const network = new ControlledNetwork();
    const worker = Worker.createLocal(network, GROUP, "worker-a", { maxConcurrency: 1 });
    const activeEntered = deferred();
    const releaseActive = deferred();
    const started: string[] = [];
    worker.register("slow", async (ctx) => {
      started.push(ctx.corrId);
      if (ctx.corrId === "queued-active") {
        activeEntered.resolve();
        await releaseActive.promise;
      }
      return ctx.corrId;
    });
    await createReleasedTask(network, "queued-active", "slow");
    await createReleasedTask(network, "queued-waiting", "slow");
    await worker.start();

    network.deliver(SUBJECT, executeMessage("queued-active", 1));
    await activeEntered.promise;
    network.deliver(SUBJECT, executeMessage("queued-waiting", 1));

    const waiters = (worker as unknown as { admissionWaiters: unknown[] }).admissionWaiters;
    expect(waiters).toHaveLength(1);
    const stopping = worker.stop({ timeoutMs: 1_000 });
    releaseActive.resolve();

    await expect(stopping).resolves.toEqual({ outcome: "drained" });
    expect(started).toEqual(["queued-active"]);
    await expect(promiseState(network, "queued-waiting")).resolves.toBe("pending");

    const acquired = await network.send<
      { id: string; version: number; pid: string; ttl: number },
      { task: Task }
    >({
      kind: "task.acquire",
      head: HEAD,
      data: { id: "queued-waiting", version: 1, pid: "worker-b", ttl: 30_000 },
    });
    expect(acquired.data.task.pid).toBe("worker-b");
  });

  it("reports an explicit unknown outcome when an active handler outlives the deadline", async () => {
    const network = new ControlledNetwork();
    const worker = Worker.createLocal(network, GROUP, "worker-a");
    const entered = deferred();
    const release = deferred();
    worker.register("slow", async () => {
      entered.resolve();
      await release.promise;
      return "done";
    });
    await createReleasedTask(network, "deadline-active", "slow");
    await worker.start();
    network.deliver(SUBJECT, executeMessage("deadline-active", 1));
    await entered.promise;

    await expect(worker.stop({ timeoutMs: 0 })).resolves.toEqual({
      outcome: "deadline",
      unknownOutcome: true,
      activeDeliveries: 1,
    });
    expect(await promiseState(network, "deadline-active")).toBe("pending");

    release.resolve();
    await expect.poll(() => promiseState(network, "deadline-active")).toBe("resolved");
  });

  it.each([false, true])(
    "waits for a delayed heartbeat before stop succeeds (fails=%s)",
    async (failHeartbeat) => {
      vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
      const unhandled: unknown[] = [];
      const onUnhandled = (reason: unknown): void => {
        unhandled.push(reason);
      };
      process.on("unhandledRejection", onUnhandled);
      const network = new HeartbeatNetwork(failHeartbeat);
      const release = deferred();

      try {
        const worker = Worker.createLocal(network, GROUP, "worker-a", { ttl: 1_000 });
        const entered = deferred();
        worker.register("slow", async () => {
          entered.resolve();
          await release.promise;
          return "done";
        });
        await createReleasedTask(network, "delayed-heartbeat", "slow");
        await worker.start();
        network.deliver(SUBJECT, executeMessage("delayed-heartbeat", 1));
        await entered.promise;

        await vi.advanceTimersByTimeAsync(1_000);
        await network.heartbeatStarted.promise;
        const stopping = worker.stop({ timeoutMs: 5_000 });
        let stopped = false;
        void stopping.then(() => {
          stopped = true;
          network.events.push("stop-returned");
        });
        release.resolve();

        await network.fulfilled.promise;
        await flushEventLoop();
        expect(stopped).toBe(false);
        network.finishHeartbeat.resolve();

        await expect(stopping).resolves.toEqual({ outcome: "drained" });
        expect(network.events.slice(-2)).toEqual(["heartbeat-finished", "stop-returned"]);
        expect(unhandled).toEqual([]);

        const sends = network.heartbeatSends;
        await vi.advanceTimersByTimeAsync(5_000);
        expect(network.heartbeatSends).toBe(sends);
      } finally {
        network.finishHeartbeat.resolve();
        release.resolve();
        process.off("unhandledRejection", onUnhandled);
      }
    },
  );

  it("drops a delivery buffered by the old subscription after stop", async () => {
    const network = new ControlledNetwork();
    const worker = Worker.createLocal(network, GROUP, "worker-a");
    let runs = 0;
    worker.register("tracked", async () => {
      runs++;
      return "done";
    });
    await createReleasedTask(network, "late-after-stop", "tracked");
    await worker.start();
    const oldSubscription = network.callback(SUBJECT);

    await worker.stop({ timeoutMs: 1_000 });
    oldSubscription(executeMessage("late-after-stop", 1));
    await flushEventLoop();

    expect(runs).toBe(0);
    await expect(promiseState(network, "late-after-stop")).resolves.toBe("pending");
    const acquired = await network.send<
      { id: string; version: number; pid: string; ttl: number },
      { task: Task }
    >({
      kind: "task.acquire",
      head: HEAD,
      data: { id: "late-after-stop", version: 1, pid: "worker-b", ttl: 30_000 },
    });
    expect(acquired.data.task.pid).toBe("worker-b");
  });

  it("does not let an old subscription delivery reach a restarted worker", async () => {
    const network = new ControlledNetwork();
    const worker = Worker.createLocal(network, GROUP, "worker-a");
    let runs = 0;
    worker.register("tracked", async () => {
      runs++;
      return "done";
    });
    await createReleasedTask(network, "late-after-restart", "tracked");
    await worker.start();
    const oldSubscription = network.callback(SUBJECT);

    await worker.stop({ timeoutMs: 1_000 });
    await worker.start();
    const currentSubscription = network.callback(SUBJECT);
    oldSubscription(executeMessage("late-after-restart", 1));
    await flushEventLoop();

    expect(runs).toBe(0);
    await expect(promiseState(network, "late-after-restart")).resolves.toBe("pending");

    currentSubscription(executeMessage("late-after-restart", 1));
    await expect.poll(() => promiseState(network, "late-after-restart")).toBe("resolved");
    await worker.stop({ timeoutMs: 1_000 });
    expect(runs).toBe(1);
  });

  it("does not resume intake when stop happens during subscription setup", async () => {
    const network = new GatedSubscribeNetwork();
    const worker = Worker.createLocal(network, GROUP, "worker-a");
    let runs = 0;
    worker.register("tracked", async () => {
      runs++;
      return "done";
    });
    await createReleasedTask(network, "stop-during-subscribe", "tracked");

    const starting = worker.start();
    await network.subscribeStarted.promise;
    const stopping = worker.stop({ timeoutMs: 1_000 });
    network.finishSubscribe.resolve();

    await expect(stopping).resolves.toEqual({ outcome: "drained" });
    await starting;
    expect(network.subscriptionCount(SUBJECT)).toBe(0);

    network.deliver(SUBJECT, executeMessage("stop-during-subscribe", 1));
    await flushEventLoop();
    expect(runs).toBe(0);
    await expect(promiseState(network, "stop-during-subscribe")).resolves.toBe("pending");
    const acquired = await network.send<
      { id: string; version: number; pid: string; ttl: number },
      { task: Task }
    >({
      kind: "task.acquire",
      head: HEAD,
      data: { id: "stop-during-subscribe", version: 1, pid: "worker-b", ttl: 30_000 },
    });
    expect(acquired.data.task.pid).toBe("worker-b");
  });
});
