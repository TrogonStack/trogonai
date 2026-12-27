import { afterEach, describe, expect, it, vi } from "vitest";
import {
  LocalNetwork,
  NatsNetwork,
  requestOrigin,
  workflowOrigin,
  type NetworkRequestOptions,
} from "../src/network.js";
import { Constant } from "../src/retry.js";
import type { RequestEnvelope, ResponseEnvelope } from "../src/wire.js";
import { Worker } from "../src/worker.js";
import { createPromise, getPromise, setupTask, SpyNetwork } from "./helpers/replayHarness.js";

const namespace = "orders";
const group = "renewals";
const pid = "shared";
const id = "job/1767225600000";
const scheduled = workflowOrigin(namespace, "schedule");
const derived = workflowOrigin(namespace, id);

// One subscription, with independent engine state behind each request origin.
class RoutedNetwork extends LocalNetwork {
  readonly scheduled = new SpyNetwork();
  readonly derived = new SpyNetwork();

  override async send<D, R>(
    env: RequestEnvelope<D>,
    options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>> {
    const origin = requestOrigin(options ?? {}, namespace);
    if (origin === scheduled) return this.scheduled.send(env);
    if (origin === derived) return this.derived.send(env);
    return super.send(env);
  }

  async deliver(version: number, origin?: string): Promise<void> {
    await this.publish(Worker.workflowSubject(namespace, group), new TextEncoder().encode(
      JSON.stringify({ kind: "execute", head: {}, data: { task: { id, version, origin } } }),
    ));
  }
}

async function sharedWorker() {
  const network = new RoutedNetwork();
  vi.spyOn(NatsNetwork, "connect").mockResolvedValue(network as unknown as NatsNetwork);
  const worker = await Worker.connect({
    url: "nats://127.0.0.1:1", group, pid, origin: namespace,
    workflowOrigins: true, maxConcurrency: 2, ttl: 2_000,
  });
  const release = Promise.withResolvers<void>();
  return { network, worker, release };
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe("workflow-scoped worker state", () => {
  it.each([1, 0])("renews equal IDs in each origin with second version %i", async (version) => {
    const { network, worker, release } = await sharedWorker();
    worker.register("hold", async () => {
      await release.promise;
      return "ok";
    });
    try {
      await setupTask(network.scheduled, id, "hold", pid, group);
      if (version === 1) {
        await setupTask(network.derived, id, "hold", pid, group);
      } else {
        await createPromise(network.derived, id, {
          "workflow:fn": "hold", "workflow:target": "workers.renewals",
        });
      }
      await worker.start();
      await network.deliver(1, scheduled);
      await network.deliver(version, derived);
      await network.deliver(version); // Old engines omit the origin on the duplicate.

      await vi.waitFor(() => {
        expect(network.scheduled.kinds).toContain("task.heartbeat");
        expect(network.derived.kinds).toContain("task.heartbeat");
      }, { timeout: 3_000 });
      release.resolve();
      await vi.waitFor(() => expect(worker.resourceCountsForTest().activeDeliveries).toBe(0));
      for (const engine of [network.scheduled, network.derived]) {
        expect(engine.kinds.filter((op) => op === "task.acquire")).toHaveLength(1);
        expect((await getPromise(engine, id))?.state).toBe("resolved");
      }
    } finally {
      release.resolve();
      await worker.stop();
      await Promise.all([network.scheduled.close(), network.derived.close()]);
    }
  });

  it("blocks settlement and discovers cancellation only in the origin that lost its lease", async () => {
    const { network, worker, release } = await sharedWorker();
    const healthy = Promise.withResolvers<void>();
    worker.register("lost", async () => {
      await release.promise;
      return "lost";
    });
    worker.register("healthy", async () => {
      await healthy.promise;
      return "healthy";
    });
    network.scheduled.intercept((env) => {
      if (env.kind === "task.heartbeat") throw Object.assign(new Error("lease lost"), { status: 409 });
      return undefined;
    });
    try {
      await setupTask(network.scheduled, id, "lost", pid, group);
      await setupTask(network.derived, id, "healthy", pid, group);
      await worker.start();
      await network.deliver(1, scheduled);
      await network.deliver(1, derived);
      await vi.waitFor(() => {
        expect(worker.resourceCountsForTest().blockedDeliveries).toBe(1);
        expect(network.derived.kinds).toContain("task.heartbeat");
      }, { timeout: 3_000 });

      healthy.resolve();
      await vi.waitFor(async () => expect((await getPromise(network.derived, id))?.state).toBe("resolved"));
      release.resolve();
      await vi.waitFor(() => expect(worker.resourceCountsForTest().activeDeliveries).toBe(0));
      expect(network.scheduled.kinds).toContain("cancel.get");
      expect(network.scheduled.kinds).not.toContain("task.fulfill");
      expect(network.derived.kinds).not.toContain("cancel.get");
      expect(worker.resourceCountsForTest().blockedDeliveries).toBe(0);
    } finally {
      healthy.resolve();
      release.resolve();
      await worker.stop();
      await Promise.all([network.scheduled.close(), network.derived.close()]);
    }
  });

  it("keeps application retry budgets separate across origins", async () => {
    const { network, worker } = await sharedWorker();
    const attempts: number[] = [];
    const handlerAttempts: number[] = [];
    worker.register("fail", async (ctx) => {
      attempts.push(ctx.retryAttempt);
      handlerAttempts.push(worker.retryAttempt(id));
      throw new Error("retry once");
    }, { retry: new Constant({ maxAttempts: 2, delayMs: 0 }) });
    worker.register("succeed", async (ctx) => {
      attempts.push(ctx.retryAttempt);
      handlerAttempts.push(worker.retryAttempt(id));
      return "ok";
    });
    try {
      await setupTask(network.scheduled, id, "fail", pid, group);
      await setupTask(network.derived, id, "succeed", pid, group);
      await worker.start();
      await network.deliver(1, scheduled);
      await vi.waitFor(() => expect(worker.resourceCountsForTest().activeDeliveries).toBe(0));
      expect(worker.retryAttempt(id, scheduled)).toBe(1);
      expect(worker.retryAttempt(id)).toBe(0);
      expect(worker.retryAttempt(id, derived)).toBe(0);
      await network.deliver(1, derived);
      await vi.waitFor(() => expect(worker.resourceCountsForTest().activeDeliveries).toBe(0));
      expect(worker.retryAttempt(id, scheduled)).toBe(1);
      await network.deliver(2, scheduled);
      await vi.waitFor(() => expect(worker.resourceCountsForTest().activeDeliveries).toBe(0));
      expect(attempts).toEqual([0, 0, 1]);
      expect(handlerAttempts).toEqual(attempts);
      expect(worker.retryAttempt(id, scheduled)).toBe(0);
      expect(worker.retryAttempt(id, derived)).toBe(0);
      expect(worker.resourceCountsForTest().attemptCounts).toBe(0);
      expect((await getPromise(network.scheduled, id))?.state).toBe("rejected");
      expect((await getPromise(network.derived, id))?.state).toBe("resolved");
    } finally {
      await worker.stop();
      await Promise.all([network.scheduled.close(), network.derived.close()]);
    }
  });
});
