import { describe, expect, it } from "vitest";
import {
  Context,
  LocalClock,
  LocalNetwork,
  LocalUnsupportedOperationError,
  Worker,
  defaultCodec,
} from "../src/index.ts";
import {
  HEAD,
  createReleasedTask,
  executeMessage,
  readPromise,
} from "./operationalEventsTestUtils.ts";

const HEAD_VERSION = "2026-04-01";

async function waitFor<T>(read: () => Promise<T | undefined>, timeoutMs = 5_000): Promise<T> {
  const deadline = Date.now() + timeoutMs;
  while (true) {
    const value = await read();
    if (value !== undefined) return value;
    if (Date.now() >= deadline) throw new Error("timed out waiting for local state");
    await new Promise<void>((resolve) => setTimeout(resolve, 10));
  }
}

describe("local capabilities", () => {
  it("reports the explicit capability flags", () => {
    const network = new LocalNetwork();
    expect(network.capabilities).toEqual({
      objectState: true,
      objectTurns: true,
      objectTurnFifo: true,
      objectInvocations: true,
      durableTimers: true,
      taskHeartbeat: true,
      promiseSettlementSequence: true,
      taskAttempt: true,
      taskRetryAccounting: false,
      scheduleExecution: false,
      compensation: true,
      engineDiscovery: false,
      payloadLimit: true,
    });
    expect(new LocalNetwork({ payloadLimitBytes: Number.POSITIVE_INFINITY }).capabilities.payloadLimit).toBe(false);
  });

  it("rejects engine discovery with the capability that is missing", async () => {
    const network = new LocalNetwork();
    const error = await network
      .send({ kind: "engine.info", head: HEAD, data: {} })
      .catch((caught: unknown) => caught);

    expect(error).toBeInstanceOf(LocalUnsupportedOperationError);
    expect(error).toMatchObject({
      operation: "engine.info",
      capability: "engineDiscovery",
      status: 400,
    });
  });

  it("acknowledges worker.announce because it never parks a task", async () => {
    const network = new LocalNetwork();
    const reply = await network.send({
      kind: "worker.announce",
      head: HEAD,
      data: { group: "g", declaration: [{ function: "f", version: "v1" }] },
    });

    expect(reply).toMatchObject({ kind: "worker.announce", data: {} });
  });

  it("rejects an unknown operation with a typed error", async () => {
    const network = new LocalNetwork();
    const error = await network
      .send({ kind: "unknown.operation", head: HEAD, data: {} })
      .catch((caught: unknown) => caught);

    expect(error).toBeInstanceOf(LocalUnsupportedOperationError);
    expect(error).toMatchObject({ operation: "unknown.operation", capability: undefined, status: 400 });
  });

  it("renews the lease recorded by a local heartbeat", async () => {
    const clock = new LocalClock(1_000);
    const network = new LocalNetwork({ clock });
    const action = {
      kind: "promise.create",
      head: { corrId: "", version: HEAD_VERSION },
      data: {
        id: "heartbeat-task",
        timeoutAt: 100_000,
        param: defaultCodec.encode([]),
        tags: { "workflow:fn": "wf", "workflow:target": "workers.g" },
      },
    };
    const created = await network.send<unknown, { task: { version: number } }>({
      kind: "task.create",
      head: HEAD,
      data: { pid: "pid", ttl: 5_000, action },
    });
    expect(network.taskLeaseExpiresAtForTest("heartbeat-task")).toBe(6_000);

    await clock.advanceTo(2_000);
    await network.send({
      kind: "task.heartbeat",
      head: HEAD,
      data: { pid: "pid", tasks: [{ id: "heartbeat-task", version: created.data.task.version }] },
    });
    expect(network.taskLeaseExpiresAtForTest("heartbeat-task")).toBe(7_000);

    await network.send({
      kind: "task.heartbeat",
      head: HEAD,
      data: { pid: "pid", tasks: [{ id: "heartbeat-task", version: created.data.task.version + 1 }] },
    });
    expect(network.taskLeaseExpiresAtForTest("heartbeat-task")).toBe(7_000);
  });
});

describe("local durable timers", () => {
  it("resolves an expired timer and times out an ordinary promise", async () => {
    const clock = new LocalClock(1_000_000);
    const network = new LocalNetwork({ clock });

    await network.send({
      kind: "promise.create",
      head: HEAD,
      data: {
        id: "timer",
        timeoutAt: clock.now() + 5_000,
        param: {},
        tags: { "workflow:timer": "true" },
      },
    });
    await network.send({
      kind: "promise.create",
      head: HEAD,
      data: { id: "ordinary", timeoutAt: clock.now() + 100, param: {}, tags: {} },
    });

    await clock.advanceBy(4_999);
    expect((await readPromise(network, "timer")).state).toBe("pending");

    await clock.advanceBy(1);
    const timer = await readPromise(network, "timer");
    expect(timer.state).toBe("resolved");
    expect(timer.settledAt).toBe(1_005_000);
    expect((await readPromise(network, "ordinary")).state).toBe("rejected_timedout");
  });

  it("resolves a timer created with a deadline already in the past", async () => {
    const clock = new LocalClock(1_000);
    const network = new LocalNetwork({ clock });
    const response = await network.send<unknown, { promise: { state: string; settledAt?: number } }>({
      kind: "promise.create",
      head: HEAD,
      data: {
        id: "past-timer",
        timeoutAt: clock.now() - 1,
        param: {},
        tags: { "workflow:timer": "true" },
      },
    });

    expect(response.data.promise.state).toBe("resolved");
    expect(response.data.promise.settledAt).toBe(999);
  });

  it("resumes a worker from the controllable clock without a wall-clock sleep", async () => {
    const clock = new LocalClock(1_000_000);
    const network = new LocalNetwork({ clock });
    const group = "timer-worker";
    const rootId = "timer-root";
    let providerCalls = 0;
    const worker = Worker.createLocal(network, group, "pid", { ttl: 60_000 });
    worker.register("wf", function* (ctx: Context) {
      yield* ctx.sleep(5_000);
      return yield* ctx.step(async () => {
        providerCalls++;
        return "done";
      });
    });

    await createReleasedTask(network, rootId, "wf", group);
    await worker.start();
    await network.publish(`workers.${group}`, executeMessage(rootId, 1));

    const timer = await waitFor(async () => {
      const promise = await readPromise(network, `${rootId}.0`).catch(() => undefined);
      return promise?.state === "pending" ? promise : undefined;
    });
    expect(timer.timeoutAt).toBe(1_005_000);
    expect(providerCalls).toBe(0);

    await clock.advanceBy(5_000);

    const root = await waitFor(async () => {
      const promise = await readPromise(network, rootId);
      return promise.state === "resolved" ? promise : undefined;
    });
    expect(defaultCodec.decode(root.value)).toBe("done");
    expect(providerCalls).toBe(1);
    expect((await readPromise(network, `${rootId}.0`)).state).toBe("resolved");
    await worker.stop();
  });
});

describe("local payload limit", () => {
  it("rejects a write with the engine status and leaves no partial state", async () => {
    const network = new LocalNetwork({ payloadLimitBytes: 600 });
    await network.send({
      kind: "promise.create",
      head: HEAD,
      data: { id: "small", timeoutAt: Date.now() + 60_000, param: { data: "x".repeat(20) }, tags: {} },
    });

    const error = await network
      .send({
        kind: "promise.create",
        head: HEAD,
        data: { id: "large", timeoutAt: Date.now() + 60_000, param: { data: "y".repeat(2_000) }, tags: {} },
      })
      .catch((caught: unknown) => caught);

    expect(error).toBeInstanceOf(Error);
    expect(error).toMatchObject({ status: 400 });
    expect((error as Error).message).toMatch(/resulting state of \d+ bytes exceeds the 600 byte payload limit/);
    await expect(readPromise(network, "large")).rejects.toMatchObject({ status: 404 });
  });

  it("does not emit listener traffic for a write rejected by the limit", async () => {
    const network = new LocalNetwork({ payloadLimitBytes: 1_000 });
    await network.send({
      kind: "promise.create",
      head: HEAD,
      data: {
        id: "approval",
        timeoutAt: Date.now() + 60_000,
        param: {},
        tags: { "workflow:external": "true" },
      },
    });
    await network.send({
      kind: "promise.register_listener",
      head: HEAD,
      data: { awaited: "approval", address: "unblock" },
    });
    let messages = 0;
    await network.subscribe("unblock", () => {
      messages++;
    });

    const error = await network
      .send({
        kind: "promise.settle",
        head: HEAD,
        data: { id: "approval", state: "resolved", value: { data: "z".repeat(2_000) } },
      })
      .catch((caught: unknown) => caught);

    expect(error).toMatchObject({ status: 400 });
    expect(messages).toBe(0);
    expect((await readPromise(network, "approval")).state).toBe("pending");
  });
});
