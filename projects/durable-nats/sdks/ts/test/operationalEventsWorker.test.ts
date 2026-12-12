import { performance } from "node:perf_hooks";
import { describe, expect, it, vi } from "vitest";
import { defaultCodec } from "../src/codec.js";
import type { Codec } from "../src/codec.js";
import type { Context } from "../src/context.js";
import { defineWorkflow } from "../src/definition.js";
import { LocalNetwork } from "../src/network.js";
import type { NetworkRequestOptions } from "../src/network.js";
import { Constant, Never } from "../src/retry.js";
import { Worker } from "../src/worker.js";
import type {
  DurablePromise,
  RequestEnvelope,
  ResponseEnvelope,
  TaskCreateResponse,
  TaskSuspendData,
} from "../src/wire.js";
import type {
  WorkerOperationalEvent,
  WorkerOperationalEventsOption,
} from "../src/operationalEvents.js";
import {
  HEAD,
  LimitedExecuteNetwork,
  RecordingNetwork,
  createPendingWait,
  createReleasedTask,
  executeMessage,
  readPromise,
  settleWait,
  waitForOperationalEvent,
} from "./operationalEventsTestUtils.js";

function deferred<T = void>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((complete) => {
    resolve = complete;
  });
  return { promise, resolve };
}

function workflowWithStep(ctx: Context, stepValue: unknown, waitId: string) {
  return (function* () {
    const stepped = yield* ctx.step((value: unknown) => value, stepValue);
    const decision = yield* ctx.external<string>(waitId);
    return `${String(stepped)}:${decision}`;
  })();
}

async function runObservedWorkflow(
  observer?: WorkerOperationalEventsOption,
): Promise<{ requests: RequestEnvelope[]; result: unknown }> {
  const inner = new LocalNetwork();
  const network = new RecordingNetwork(inner);
  const group = "ops-isolation";
  const rootId = "ops-isolation-root";
  const waitId = "ops-isolation-wait";
  await createPendingWait(inner, waitId);
  await createReleasedTask(inner, rootId, "workflow", group);

  const worker = Worker.createLocal(
    network,
    group,
    "pid",
    observer === undefined ? { ttl: 60_000 } : { ttl: 60_000, operationalEvents: observer },
  );
  worker.register("workflow", function* (ctx: Context) {
    return yield* workflowWithStep(ctx, 5, waitId);
  });
  await worker.start();
  await network.publish(`workers.${group}`, executeMessage(rootId, 1));
  await vi.waitFor(() => {
    expect(network.requests.some((request) => request.kind === "task.suspend")).toBe(true);
  });

  await settleWait(inner, waitId, "approved");
  await vi.waitFor(async () => {
    expect((await readPromise(inner, rootId)).state).toBe("resolved");
  });
  await worker.stop();

  const root = await readPromise(inner, rootId);
  return {
    requests: [...network.requests],
    result: root.state === "resolved" ? defaultCodec.decode(root.value) : undefined,
  };
}

class LostFulfillNetwork extends RecordingNetwork {
  override async send<D, R>(
    env: RequestEnvelope<D>,
    options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>> {
    if (env.kind === "task.fulfill") {
      throw Object.assign(new Error("lease conflict"), { status: 409 });
    }
    return super.send(env, options);
  }
}

class LostAcquireNetwork extends RecordingNetwork {
  override async send<D, R>(
    env: RequestEnvelope<D>,
    options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>> {
    if (env.kind === "task.acquire") {
      throw Object.assign(new Error("lease conflict"), { status: 409 });
    }
    return super.send(env, options);
  }
}

class LostReleaseNetwork extends LimitedExecuteNetwork {
  constructor(inner: LocalNetwork) {
    super(inner, 2);
  }

  override async send<D, R>(
    env: RequestEnvelope<D>,
    options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>> {
    if (env.kind === "task.release") {
      throw Object.assign(new Error("lease conflict"), { status: 409 });
    }
    return super.send(env, options);
  }
}

class SettleOnSuspendNetwork extends RecordingNetwork {
  private settled = false;

  override async send<D, R>(
    env: RequestEnvelope<D>,
    options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>> {
    if (env.kind === "task.suspend" && !this.settled) {
      this.settled = true;
      const data = env.data as TaskSuspendData;
      const awaited = data.actions[0]?.data.awaited;
      if (awaited !== undefined) {
        await settleWait(this.inner, awaited, "approved");
      }
    }
    return super.send(env, options);
  }
}

class RejectSuspendNetwork extends RecordingNetwork {
  override async send<D, R>(
    env: RequestEnvelope<D>,
    options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>> {
    if (env.kind === "task.suspend") {
      throw Object.assign(new Error("not found"), { status: 404 });
    }
    return super.send(env, options);
  }
}

class BadPreloadNetwork extends RecordingNetwork {
  override async send<D, R>(
    env: RequestEnvelope<D>,
    options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>> {
    const response = await super.send<D, R>(env, options);
    if (env.kind !== "task.acquire") return response;
    const data = response.data as TaskCreateResponse;
    const preload: DurablePromise = {
      id: "bad-preload",
      state: "resolved",
      param: { data: "!!!" },
      value: {},
      tags: {},
      timeoutAt: 4_000_000_000_000,
      createdAt: 0,
    };
    return {
      ...response,
      data: { ...data, preload: [preload] },
    } as ResponseEnvelope<R>;
  }
}

class BadResumePreloadNetwork extends SettleOnSuspendNetwork {
  override async send<D, R>(
    env: RequestEnvelope<D>,
    options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>> {
    const response = await super.send<D, R>(env, options);
    if (env.kind !== "task.suspend" || response.head.status !== 300) return response;
    const preload: DurablePromise = {
      id: "bad-resume-preload",
      state: "resolved",
      param: { data: "!!!" },
      value: {},
      tags: {},
      timeoutAt: 4_000_000_000_000,
      createdAt: 0,
    };
    return {
      ...response,
      data: { preload: [preload] },
    } as ResponseEnvelope<R>;
  }
}

describe("worker operational events", () => {
  it("emits admitted and completed for a successful handler", async () => {
    const inner = new LocalNetwork();
    const network = new RecordingNetwork(inner);
    const events: WorkerOperationalEvent[] = [];
    const worker = Worker.createLocal(network, "ops-complete", "pid", {
      operationalEvents: (event) => { events.push(event); },
    });
    worker.register("ok", async () => "done");
    await createReleasedTask(inner, "ops-complete-root", "ok", "ops-complete");
    await worker.start();

    await network.publish("workers.ops-complete", executeMessage("ops-complete-root", 1));

    await vi.waitFor(async () => {
      expect((await readPromise(inner, "ops-complete-root")).state).toBe("resolved");
    });
    await waitForOperationalEvent(events, (event) => event.name === "handler_finished");
    expect(events).toEqual([
      { name: "handler_admitted", unit: "count" },
      { name: "handler_finished", unit: "count", outcome: "completed" },
    ]);
    await worker.stop();
  });

  it("emits failed when a handler exhausts its retry policy", async () => {
    const inner = new LocalNetwork();
    const network = new RecordingNetwork(inner);
    const events: WorkerOperationalEvent[] = [];
    const worker = Worker.createLocal(network, "ops-failed", "pid", {
      operationalEvents: (event) => { events.push(event); },
    });
    worker.register("boom", async () => {
      throw new Error("boom");
    }, { retry: new Never() });
    await createReleasedTask(inner, "ops-failed-root", "boom", "ops-failed");
    await worker.start();

    await network.publish("workers.ops-failed", executeMessage("ops-failed-root", 1));

    await vi.waitFor(async () => {
      expect((await readPromise(inner, "ops-failed-root")).state).toBe("rejected");
    });
    await waitForOperationalEvent(events, (event) => event.name === "handler_finished");
    expect(events).toEqual([
      { name: "handler_admitted", unit: "count" },
      { name: "handler_finished", unit: "count", outcome: "failed" },
    ]);
    await worker.stop();
  });

  it("emits failed when no handler is registered", async () => {
    const errors = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      const inner = new LocalNetwork();
      const network = new RecordingNetwork(inner);
      const events: WorkerOperationalEvent[] = [];
      const worker = Worker.createLocal(network, "ops-missing", "pid", {
        operationalEvents: (event) => { events.push(event); },
      });
      worker.register("other", async () => "ok");
      await createReleasedTask(inner, "ops-missing-root", "missing", "ops-missing");
      await worker.start();

      await network.publish("workers.ops-missing", executeMessage("ops-missing-root", 1));

      await waitForOperationalEvent(events, (event) => event.name === "handler_finished");
      expect(events).toEqual([
        { name: "handler_admitted", unit: "count" },
        { name: "handler_finished", unit: "count", outcome: "failed" },
      ]);
      await worker.stop();
    } finally {
      errors.mockRestore();
    }
  });

  it("emits failed when the recorded input cannot be decoded", async () => {
    const inner = new LocalNetwork();
    const network = new RecordingNetwork(inner);
    const events: WorkerOperationalEvent[] = [];
    const group = "ops-decode";
    const rootId = "ops-decode-root";
    const worker = Worker.createLocal(network, group, "pid", {
      operationalEvents: (event) => { events.push(event); },
    });
    worker.register("ok", async () => "done");
    const action = {
      kind: "promise.create",
      head: HEAD,
      data: {
        id: rootId,
        timeoutAt: 4_000_000_000_000,
        param: { data: "!!!" },
        tags: { "workflow:fn": "ok", "workflow:target": `workers.${group}` },
      },
    };
    const created = await inner.send<unknown, { task: { version: number } }>({
      kind: "task.create",
      head: HEAD,
      data: { pid: "starter", ttl: 60_000, action },
    });
    await inner.send({
      kind: "task.release",
      head: HEAD,
      data: { id: rootId, version: created.data.task.version },
    });
    await worker.start();

    await network.publish(`workers.${group}`, executeMessage(rootId, 1));

    await waitForOperationalEvent(events, (event) => event.name === "handler_finished");
    expect(events).toEqual([
      { name: "handler_admitted", unit: "count" },
      { name: "handler_finished", unit: "count", outcome: "failed" },
    ]);
    await worker.stop();
  });

  it("emits failed when typed input validation rejects the call", async () => {
    const inner = new LocalNetwork();
    const network = new RecordingNetwork(inner);
    const events: WorkerOperationalEvent[] = [];
    const worker = Worker.createLocal(network, "ops-validation", "pid", {
      operationalEvents: (event) => { events.push(event); },
    });
    const definition = defineWorkflow({
      name: "validated",
      validate: () => false,
      handler: async () => "ok",
    });
    worker.register(definition);
    await createReleasedTask(inner, "ops-validation-root", "validated", "ops-validation");
    await worker.start();

    await network.publish("workers.ops-validation", executeMessage("ops-validation-root", 1));

    await waitForOperationalEvent(events, (event) => event.name === "handler_finished");
    expect(events).toEqual([
      { name: "handler_admitted", unit: "count" },
      { name: "handler_finished", unit: "count", outcome: "failed" },
    ]);
    await worker.stop();
  });

  it("emits failed when preloaded child data cannot be decoded", async () => {
    const inner = new LocalNetwork();
    const network = new BadPreloadNetwork(inner);
    const events: WorkerOperationalEvent[] = [];
    const worker = Worker.createLocal(network, "ops-preload-decode", "pid", {
      operationalEvents: (event) => { events.push(event); },
    });
    worker.register("ok", async () => "done");
    await createReleasedTask(inner, "ops-preload-decode-root", "ok", "ops-preload-decode");
    await worker.start();

    await network.publish(
      "workers.ops-preload-decode",
      executeMessage("ops-preload-decode-root", 1),
    );

    await waitForOperationalEvent(events, (event) => event.name === "handler_finished");
    expect(events).toEqual([
      { name: "handler_admitted", unit: "count" },
      { name: "handler_finished", unit: "count", outcome: "failed" },
    ]);
    await worker.stop();
  });

  it("emits failed when replay cannot decode a recorded child value", async () => {
    let corrupt = false;
    let corruptData: string | undefined;
    const codec: Codec = {
      encode: (value) => defaultCodec.encode(value),
      decode: (value) => {
        if (corrupt && value.data === corruptData) {
          throw new Error("corrupt child value");
        }
        return defaultCodec.decode(value);
      },
    };
    const inner = new LocalNetwork();
    const network = new RecordingNetwork(inner);
    const events: WorkerOperationalEvent[] = [];
    const group = "ops-replay-decode";
    const rootId = "ops-replay-decode-root";
    const waitId = "ops-replay-decode-wait";
    const worker = Worker.createLocal(network, group, "pid", {
      codec,
      operationalEvents: (event) => { events.push(event); },
    });
    worker.register("workflow", function* (ctx: Context) {
      const stepped = yield* ctx.step((value: unknown) => Number(value) + 1, 1);
      yield* ctx.external(waitId);
      return stepped;
    });
    await createPendingWait(inner, waitId);
    await createReleasedTask(inner, rootId, "workflow", group);
    await worker.start();
    await network.publish(`workers.${group}`, executeMessage(rootId, 1));
    await waitForOperationalEvent(
      events,
      (event) => event.name === "handler_finished" && event.outcome === "suspended",
    );

    const child = await readPromise(inner, `${rootId}.0`);
    corruptData = child.value.data;
    corrupt = true;
    await settleWait(inner, waitId, "approved");

    await waitForOperationalEvent(
      events,
      (event) => event.name === "handler_finished" && event.outcome === "failed",
    );
    expect(events).toContainEqual({
      name: "replay_performed",
      unit: "count",
      recordedSteps: 1,
      matched: true,
    });
    await worker.stop();
  });

  it("emits failed when an immediate resume preload cannot be decoded", async () => {
    const inner = new LocalNetwork();
    const network = new BadResumePreloadNetwork(inner);
    const events: WorkerOperationalEvent[] = [];
    const group = "ops-resume-preload";
    const rootId = "ops-resume-preload-root";
    const waitId = "ops-resume-preload-wait";
    const worker = Worker.createLocal(network, group, "pid", {
      operationalEvents: (event) => { events.push(event); },
    });
    worker.register("workflow", function* (ctx: Context) {
      return yield* workflowWithStep(ctx, 1, waitId);
    });
    await createPendingWait(inner, waitId);
    await createReleasedTask(inner, rootId, "workflow", group);
    await worker.start();

    await network.publish(`workers.${group}`, executeMessage(rootId, 1));

    await waitForOperationalEvent(
      events,
      (event) => event.name === "handler_finished" && event.outcome === "failed",
    );
    expect(events.map((event) => event.name)).toEqual([
      "handler_admitted",
      "wait_latency",
      "handler_finished",
    ]);
    await worker.stop();
  });

  it("emits failed when a pending in-flight marker interrupts the handler", async () => {
    const inner = new LocalNetwork();
    const network = new RecordingNetwork(inner);
    const events: WorkerOperationalEvent[] = [];
    const group = "ops-marker";
    const rootId = "ops-marker-root";
    const worker = Worker.createLocal(network, group, "pid", {
      operationalEvents: (event) => { events.push(event); },
    });
    worker.register("nonidem", async () => "done", { idempotent: false });
    await createReleasedTask(inner, rootId, "nonidem", group);
    await inner.send({
      kind: "promise.create",
      head: HEAD,
      data: {
        id: `${rootId}.inflight.0`,
        timeoutAt: Number.MAX_SAFE_INTEGER,
        param: { headers: {}, data: "" },
        tags: { "workflow:parent": rootId, "workflow:marker": "inflight" },
      },
    });
    await worker.start();

    await network.publish(`workers.${group}`, executeMessage(rootId, 1));

    await waitForOperationalEvent(events, (event) => event.name === "handler_finished");
    expect(events).toEqual([
      { name: "handler_admitted", unit: "count" },
      { name: "handler_finished", unit: "count", outcome: "failed" },
    ]);
    await worker.stop();
  });

  it("emits released when a retry releases the task", async () => {
    const inner = new LocalNetwork();
    const network = new LimitedExecuteNetwork(inner, 1);
    const events: WorkerOperationalEvent[] = [];
    const worker = Worker.createLocal(network, "ops-released", "pid", {
      operationalEvents: (event) => { events.push(event); },
    });
    worker.register("flaky", async () => {
      throw new Error("retry");
    }, { retry: new Constant({ maxAttempts: 2, delayMs: 0 }) });
    await createReleasedTask(inner, "ops-released-root", "flaky", "ops-released");
    await worker.start();

    await network.publish("workers.ops-released", executeMessage("ops-released-root", 1));

    await waitForOperationalEvent(events, (event) => event.name === "handler_finished");
    expect(events).toEqual([
      { name: "handler_admitted", unit: "count" },
      { name: "handler_finished", unit: "count", outcome: "released" },
    ]);
    await worker.stop();
  });

  it("emits released after a non-idempotent handler releases for retry", async () => {
    const inner = new LocalNetwork();
    const network = new LimitedExecuteNetwork(inner, 1);
    const events: WorkerOperationalEvent[] = [];
    const worker = Worker.createLocal(network, "ops-nonidem-released", "pid", {
      operationalEvents: (event) => { events.push(event); },
    });
    worker.register("flaky", async () => {
      throw new Error("retry");
    }, {
      idempotent: false,
      retry: new Constant({ maxAttempts: 2, delayMs: 0 }),
    });
    await createReleasedTask(inner, "ops-nonidem-released-root", "flaky", "ops-nonidem-released");
    await worker.start();

    await network.publish(
      "workers.ops-nonidem-released",
      executeMessage("ops-nonidem-released-root", 1),
    );

    await waitForOperationalEvent(events, (event) => event.name === "handler_finished");
    expect(events).toEqual([
      { name: "handler_admitted", unit: "count" },
      { name: "handler_finished", unit: "count", outcome: "released" },
    ]);
    await worker.stop();
  });

  it("emits released when a generator retry releases the task", async () => {
    const inner = new LocalNetwork();
    const network = new LimitedExecuteNetwork(inner, 1);
    const events: WorkerOperationalEvent[] = [];
    const worker = Worker.createLocal(network, "ops-generator-released", "pid", {
      operationalEvents: (event) => { events.push(event); },
    });
    worker.register("flaky", function* () {
      throw new Error("retry");
    }, { retry: new Constant({ maxAttempts: 2, delayMs: 0 }) });
    await createReleasedTask(inner, "ops-generator-released-root", "flaky", "ops-generator-released");
    await worker.start();

    await network.publish(
      "workers.ops-generator-released",
      executeMessage("ops-generator-released-root", 1),
    );

    await waitForOperationalEvent(events, (event) => event.name === "handler_finished");
    expect(events).toEqual([
      { name: "handler_admitted", unit: "count" },
      { name: "handler_finished", unit: "count", outcome: "released" },
    ]);
    await worker.stop();
  });

  it("emits failed when a generator exhausts its retry policy", async () => {
    const inner = new LocalNetwork();
    const network = new LimitedExecuteNetwork(inner, 1);
    const events: WorkerOperationalEvent[] = [];
    const worker = Worker.createLocal(network, "ops-generator-failed", "pid", {
      operationalEvents: (event) => { events.push(event); },
    });
    worker.register("boom", function* () {
      throw new Error("boom");
    }, { retry: new Never() });
    await createReleasedTask(inner, "ops-generator-failed-root", "boom", "ops-generator-failed");
    await worker.start();

    await network.publish(
      "workers.ops-generator-failed",
      executeMessage("ops-generator-failed-root", 1),
    );

    await waitForOperationalEvent(events, (event) => event.name === "handler_finished");
    expect(events).toEqual([
      { name: "handler_admitted", unit: "count" },
      { name: "handler_finished", unit: "count", outcome: "failed" },
    ]);
    await worker.stop();
  });

  it("emits ownership loss with a bounded reason before finishing", async () => {
    const inner = new LocalNetwork();
    const network = new LostFulfillNetwork(inner);
    const events: WorkerOperationalEvent[] = [];
    const worker = Worker.createLocal(network, "ops-lost", "pid", {
      operationalEvents: (event) => { events.push(event); },
    });
    worker.register("ok", async () => "done");
    await createReleasedTask(inner, "ops-lost-root", "ok", "ops-lost");
    await worker.start();

    await network.publish("workers.ops-lost", executeMessage("ops-lost-root", 1));

    await waitForOperationalEvent(events, (event) => event.name === "handler_finished");
    expect(events).toEqual([
      { name: "handler_admitted", unit: "count" },
      { name: "ownership_lost", unit: "count", reason: "lease_conflict" },
      { name: "handler_finished", unit: "count", outcome: "lost_ownership" },
    ]);
    await worker.stop();
  });

  it("emits ownership loss when a missing handler loses its settlement lease", async () => {
    const errors = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      const inner = new LocalNetwork();
      const network = new LostFulfillNetwork(inner);
      const events: WorkerOperationalEvent[] = [];
      const worker = Worker.createLocal(network, "ops-missing-lost", "pid", {
        operationalEvents: (event) => { events.push(event); },
      });
      worker.register("other", async () => "ok");
      await createReleasedTask(inner, "ops-missing-lost-root", "missing", "ops-missing-lost");
      await worker.start();

      await network.publish("workers.ops-missing-lost", executeMessage("ops-missing-lost-root", 1));

      await waitForOperationalEvent(events, (event) => event.name === "handler_finished");
      expect(events).toEqual([
        { name: "handler_admitted", unit: "count" },
        { name: "ownership_lost", unit: "count", reason: "lease_conflict" },
        { name: "handler_finished", unit: "count", outcome: "lost_ownership" },
      ]);
      await worker.stop();
    } finally {
      errors.mockRestore();
    }
  });

  it("emits ownership loss when a retry release loses its lease", async () => {
    const errors = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      const inner = new LocalNetwork();
      const network = new LostReleaseNetwork(inner);
      const events: WorkerOperationalEvent[] = [];
      const group = "ops-release-lost";
      const rootId = "ops-release-lost-root";
      const waitId = "ops-release-lost-wait";
      const worker = Worker.createLocal(network, group, "pid", {
        operationalEvents: (event) => { events.push(event); },
      });
      const step = (value: unknown) => value;
      worker.register("workflow", function* (ctx: Context) {
        const value = yield* ctx.step(step, 1);
        yield* ctx.external(waitId);
        return value;
      });
      await createPendingWait(inner, waitId);
      await createReleasedTask(inner, rootId, "workflow", group);
      await worker.start();
      await network.publish(`workers.${group}`, executeMessage(rootId, 1));
      await waitForOperationalEvent(
        events,
        (event) => event.name === "handler_finished" && event.outcome === "suspended",
      );

      await worker.stop();
      const replacement = Worker.createLocal(network, group, "pid", {
        operationalEvents: (event) => { events.push(event); },
      });
      replacement.register("workflow", function* (ctx: Context) {
        const value = yield* ctx.step(step, 2);
        yield* ctx.external(waitId);
        return value;
      });
      await replacement.start();
      await settleWait(inner, waitId, "approved");

      await waitForOperationalEvent(
        events,
        (event) => event.name === "handler_finished" && event.outcome === "lost_ownership",
      );
      expect(events).toContainEqual({
        name: "ownership_lost",
        unit: "count",
        reason: "lease_conflict",
      });
      await replacement.stop();
    } finally {
      errors.mockRestore();
    }
  });

  it("measures immediate resume latency and replay within one delivery", async () => {
    const inner = new LocalNetwork();
    const network = new SettleOnSuspendNetwork(inner);
    const events: WorkerOperationalEvent[] = [];
    const group = "ops-immediate";
    const rootId = "ops-immediate-root";
    const waitId = "ops-immediate-wait";
    const worker = Worker.createLocal(network, group, "pid", {
      operationalEvents: (event) => { events.push(event); },
    });
    worker.register("workflow", function* (ctx: Context) {
      return yield* workflowWithStep(ctx, 5, waitId);
    });
    await createPendingWait(inner, waitId);
    await createReleasedTask(inner, rootId, "workflow", group);
    await worker.start();

    await network.publish(`workers.${group}`, executeMessage(rootId, 1));

    await vi.waitFor(async () => {
      expect((await readPromise(inner, rootId)).state).toBe("resolved");
    });
    await waitForOperationalEvent(events, (event) => event.name === "handler_finished");
    expect(events.map((event) => event.name)).toEqual([
      "handler_admitted",
      "wait_latency",
      "replay_performed",
      "handler_finished",
    ]);
    const wait = events.find((event) => event.name === "wait_latency");
    expect(wait).toMatchObject({ unit: "ms", resume: "immediate" });
    if (wait?.name === "wait_latency") {
      expect(Number.isInteger(wait.waitMs)).toBe(true);
      expect(wait.waitMs).toBeGreaterThanOrEqual(0);
    }
    expect(events).toContainEqual({
      name: "replay_performed",
      unit: "count",
      recordedSteps: 1,
      matched: true,
    });
    await worker.stop();
  });

  it("marks replay false when a recorded call no longer matches", async () => {
    const errors = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      const inner = new LocalNetwork();
      const network = new LimitedExecuteNetwork(inner, 2);
      const events: WorkerOperationalEvent[] = [];
      const group = "ops-replay-mismatch";
      const rootId = "ops-replay-mismatch-root";
      const waitId = "ops-replay-mismatch-wait";
      const worker = Worker.createLocal(network, group, "pid", {
        operationalEvents: (event) => { events.push(event); },
      });
      const step = (value: unknown) => value;
      worker.register("workflow", function* (ctx: Context) {
        const value = yield* ctx.step(step, 1);
        yield* ctx.external(waitId);
        return value;
      });
      await createPendingWait(inner, waitId);
      await createReleasedTask(inner, rootId, "workflow", group);
      await worker.start();
      await network.publish(`workers.${group}`, executeMessage(rootId, 1));
      await waitForOperationalEvent(
        events,
        (event) => event.name === "handler_finished" && event.outcome === "suspended",
      );

      await worker.stop();
      const replacement = Worker.createLocal(network, group, "pid", {
        operationalEvents: (event) => { events.push(event); },
      });
      replacement.register("workflow", function* (ctx: Context) {
        const value = yield* ctx.step(step, 2);
        yield* ctx.external(waitId);
        return value;
      });
      await replacement.start();
      await settleWait(inner, waitId, "approved");

      await waitForOperationalEvent(
        events,
        (event) => event.name === "replay_performed" && !event.matched,
      );
      expect(events).toContainEqual({
        name: "replay_performed",
        unit: "count",
        recordedSteps: 1,
        matched: false,
      });
      await waitForOperationalEvent(
        events,
        (event) => event.name === "handler_finished" && event.outcome === "released",
      );
      await replacement.stop();
    } finally {
      errors.mockRestore();
    }
  });

  it("emits a zero-step replay event when replay consumes nothing", async () => {
    const errors = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      const inner = new LocalNetwork();
      const network = new LimitedExecuteNetwork(inner, 2);
      const events: WorkerOperationalEvent[] = [];
      const group = "ops-replay-unconsumed";
      const rootId = "ops-replay-unconsumed-root";
      const waitId = "ops-replay-unconsumed-wait";
      const worker = Worker.createLocal(network, group, "pid", {
        operationalEvents: (event) => { events.push(event); },
      });
      const step = (value: unknown) => value;
      worker.register("workflow", function* (ctx: Context) {
        yield* ctx.step(step, 1);
        yield* ctx.step(step, 2);
        yield* ctx.external(waitId);
        return "first";
      });
      await createPendingWait(inner, waitId);
      await createReleasedTask(inner, rootId, "workflow", group);
      await worker.start();
      await network.publish(`workers.${group}`, executeMessage(rootId, 1));
      await waitForOperationalEvent(
        events,
        (event) => event.name === "handler_finished" && event.outcome === "suspended",
      );

      await worker.stop();
      const replacement = Worker.createLocal(network, group, "pid", {
        operationalEvents: (event) => { events.push(event); },
      });
      replacement.register("workflow", function* () {
        return "changed";
      });
      await replacement.start();
      await settleWait(inner, waitId, "approved");

      await waitForOperationalEvent(
        events,
        (event) => event.name === "replay_performed" && !event.matched,
      );
      expect(events).toContainEqual({
        name: "replay_performed",
        unit: "count",
        recordedSteps: 0,
        matched: false,
      });
      await replacement.stop();
    } finally {
      errors.mockRestore();
    }
  });

  it("counts observer failures and drops events left at shutdown", async () => {
    const failedEvents: WorkerOperationalEvent[] = [];
    const failedInner = new LocalNetwork();
    const failedNetwork = new RecordingNetwork(failedInner);
    const failedWorker = Worker.createLocal(failedNetwork, "ops-observer-failed", "pid", {
      operationalEvents: (event) => {
        failedEvents.push(event);
        throw new Error("observer failed");
      },
    });
    failedWorker.register("ok", async () => "done");
    await createReleasedTask(
      failedInner,
      "ops-observer-failed-root",
      "ok",
      "ops-observer-failed",
    );
    await failedWorker.start();
    await failedNetwork.publish(
      "workers.ops-observer-failed",
      executeMessage("ops-observer-failed-root", 1),
    );
    await vi.waitFor(() => {
      expect(failedWorker.operationalEventStats().failed).toBe(2);
    });
    expect(failedEvents).toHaveLength(2);
    await failedWorker.stop();

    const entered = deferred();
    const release = deferred();
    const observerStarted = deferred();
    const inner = new LocalNetwork();
    const network = new RecordingNetwork(inner);
    const worker = Worker.createLocal(network, "ops-observer-dropped", "pid", {
      operationalEvents: () => {
        observerStarted.resolve();
        return new Promise<void>(() => {});
      },
    });
    worker.register("slow", async () => {
      entered.resolve();
      await release.promise;
      return "done";
    });
    await createReleasedTask(inner, "ops-observer-dropped-root", "slow", "ops-observer-dropped");
    await worker.start();
    await network.publish(
      "workers.ops-observer-dropped",
      executeMessage("ops-observer-dropped-root", 1),
    );
    await observerStarted.promise;
    await entered.promise;
    release.resolve();
    await vi.waitFor(async () => {
      expect((await readPromise(inner, "ops-observer-dropped-root")).state).toBe("resolved");
    });

    const stopStartedAt = performance.now();
    await worker.stop();
    expect(performance.now() - stopStartedAt).toBeLessThan(1_000);
    expect(worker.operationalEventStats()).toEqual({ dropped: 1, failed: 0 });
  });

  it("keeps outcomes and worker requests identical across observer behavior", async () => {
    const without = await runObservedWorkflow();
    const throwing = await runObservedWorkflow(() => {
      throw new Error("observer failure");
    });
    const slow = await runObservedWorkflow(async () => {
      await new Promise((resolve) => setTimeout(resolve, 10));
    });

    expect(throwing.result).toEqual(without.result);
    expect(slow.result).toEqual(without.result);
    expect(throwing.requests).toEqual(without.requests);
    expect(slow.requests).toEqual(without.requests);
  });

  it("keeps a never-resolving observer off the heartbeat and shutdown paths", async () => {
    const inner = new LocalNetwork();
    let heartbeats = 0;
    const observedNetwork = new (class extends RecordingNetwork {
      override async send<D, R>(
        env: RequestEnvelope<D>,
        options?: NetworkRequestOptions,
      ): Promise<ResponseEnvelope<R>> {
        if (env.kind === "task.heartbeat") heartbeats++;
        return super.send(env, options);
      }
    })(inner);
    const worker = Worker.createLocal(observedNetwork, "ops-heartbeat", "pid", {
      ttl: 1_000,
      operationalEvents: () => new Promise<void>(() => {}),
    });
    worker.register("slow", async () => {
      await new Promise((resolve) => setTimeout(resolve, 1_100));
      return "done";
    });
    await createReleasedTask(inner, "ops-heartbeat-root", "slow", "ops-heartbeat");
    await worker.start();

    await observedNetwork.publish(
      "workers.ops-heartbeat",
      executeMessage("ops-heartbeat-root", 1),
    );

    await vi.waitFor(async () => {
      expect((await readPromise(inner, "ops-heartbeat-root")).state).toBe("resolved");
    }, { timeout: 2_500 });
    expect(heartbeats).toBeGreaterThan(0);

    const stopStartedAt = performance.now();
    await worker.stop();
    expect(performance.now() - stopStartedAt).toBeLessThan(1_000);
  });

  it("bounds and clears the suspension tracker", async () => {
    const worker = Worker.createLocal(new LocalNetwork(), "ops-tracker", "pid");
    const internals = worker as unknown as {
      suspendedWaits: Map<string, number>;
      rememberSuspension(taskId: string, version: number): void;
      takeWaitLatency(taskId: string, version: number): unknown;
    };

    for (let index = 0; index < 1_030; index++) {
      internals.rememberSuspension(`task-${index}`, 1);
    }

    expect(internals.suspendedWaits.size).toBe(1_024);
    expect(internals.suspendedWaits.has(JSON.stringify(["task-0", 1]))).toBe(false);
    expect(internals.suspendedWaits.has(JSON.stringify(["task-1029", 1]))).toBe(true);
    internals.rememberSuspension("task-500", 1);
    expect(internals.suspendedWaits.has(JSON.stringify(["task-6", 1]))).toBe(true);
    expect(internals.suspendedWaits.size).toBe(1_024);
    expect(internals.takeWaitLatency("task-0", 1)).toBeUndefined();
    expect(internals.takeWaitLatency("task-1029", 1)).toMatchObject({
      name: "wait_latency",
      resume: "redelivery",
    });
    expect(internals.takeWaitLatency("task-1029", 1)).toBeUndefined();
    expect(internals.suspendedWaits.size).toBe(1_023);

    await worker.stop();
    expect(internals.suspendedWaits.size).toBe(0);
  });

  it("clears the suspension tracker when acquisition fails", async () => {
    const inner = new LocalNetwork();
    const network = new LostAcquireNetwork(inner);
    const events: WorkerOperationalEvent[] = [];
    const group = "ops-acquire-cleanup";
    const rootId = "ops-acquire-cleanup-root";
    const worker = Worker.createLocal(network, group, "pid", {
      operationalEvents: (event) => { events.push(event); },
    });
    worker.register("ok", async () => "done");
    await createReleasedTask(inner, rootId, "ok", group);
    await worker.start();
    const internals = worker as unknown as { suspendedWaits: Map<string, number> };
    const key = JSON.stringify([rootId, 1]);
    internals.suspendedWaits.set(key, performance.now());

    await network.publish(`workers.${group}`, executeMessage(rootId, 1));

    await waitForOperationalEvent(events, (event) => event.name === "ownership_lost");
    expect(internals.suspendedWaits.has(key)).toBe(false);
    await worker.stop();
  });

  it("rebuilds observer delivery and clears suspension state on restart", async () => {
    const inner = new LocalNetwork();
    const network = new RecordingNetwork(inner);
    const events: WorkerOperationalEvent[] = [];
    const group = "ops-restart";
    const worker = Worker.createLocal(network, group, "pid", {
      operationalEvents: (event) => { events.push(event); },
    });
    worker.register("ok", async () => "done");
    await createReleasedTask(inner, "ops-restart-root-1", "ok", group);
    await worker.start();
    await network.publish(`workers.${group}`, executeMessage("ops-restart-root-1", 1));
    await vi.waitFor(async () => {
      expect((await readPromise(inner, "ops-restart-root-1")).state).toBe("resolved");
    });
    await waitForOperationalEvent(events, (event) => event.name === "handler_finished");

    const internals = worker as unknown as {
      operationalEvents: {
        emit(event: WorkerOperationalEvent): void;
        stats(): { dropped: number; failed: number };
      };
      suspendedWaits: Map<string, number>;
    };
    const firstDispatcher = internals.operationalEvents;
    firstDispatcher.emit({ name: "handler_admitted", unit: "count" });
    internals.suspendedWaits.set("stale", performance.now());

    await worker.start();

    expect(firstDispatcher.stats().dropped).toBe(1);
    expect(internals.operationalEvents).not.toBe(firstDispatcher);
    expect(worker.operationalEventStats()).toEqual({ dropped: 0, failed: 0 });
    expect(internals.suspendedWaits.size).toBe(0);

    const priorEvents = events.length;
    await createReleasedTask(inner, "ops-restart-root-2", "ok", group);
    await network.publish(`workers.${group}`, executeMessage("ops-restart-root-2", 1));
    await vi.waitFor(async () => {
      expect((await readPromise(inner, "ops-restart-root-2")).state).toBe("resolved");
    });
    await vi.waitFor(() => {
      expect(events.length).toBeGreaterThanOrEqual(priorEvents + 2);
    });
    await worker.stop();
  });

  it("does not construct a dispatcher when no observer is configured", () => {
    const worker = Worker.createLocal(new LocalNetwork(), "ops-no-observer", "pid");

    expect((worker as unknown as { operationalEvents: unknown }).operationalEvents).toBeUndefined();
    expect(worker.operationalEventStats()).toEqual({ dropped: 0, failed: 0 });
  });

  it("does not track a suspension that the engine did not commit", async () => {
    const inner = new LocalNetwork();
    const network = new RejectSuspendNetwork(inner);
    const events: WorkerOperationalEvent[] = [];
    const group = "ops-uncommitted";
    const rootId = "ops-uncommitted-root";
    const waitId = "ops-uncommitted-wait";
    const worker = Worker.createLocal(network, group, "pid", {
      operationalEvents: (event) => { events.push(event); },
    });
    worker.register("workflow", function* (ctx: Context) {
      return yield* workflowWithStep(ctx, 1, waitId);
    });
    await createPendingWait(inner, waitId);
    await createReleasedTask(inner, rootId, "workflow", group);
    await worker.start();

    await network.publish(`workers.${group}`, executeMessage(rootId, 1));

    await waitForOperationalEvent(
      events,
      (event) => event.name === "handler_finished" && event.outcome === "suspended",
    );
    const internals = worker as unknown as { suspendedWaits: Map<string, number> };
    expect(internals.suspendedWaits.size).toBe(0);
    await worker.stop();
  });

  it("omits wait latency when a replacement worker resumes the task", async () => {
    const inner = new LocalNetwork();
    const group = "ops-replacement";
    const rootId = "ops-replacement-root";
    const waitId = "ops-replacement-wait";
    const firstEvents: WorkerOperationalEvent[] = [];
    const firstNetwork = new RecordingNetwork(inner);
    const first = Worker.createLocal(firstNetwork, group, "pid-1", {
      operationalEvents: (event) => { firstEvents.push(event); },
    });
    const register = (worker: Worker) => {
      worker.register("workflow", function* (ctx: Context) {
        return yield* workflowWithStep(ctx, 1, waitId);
      });
    };
    register(first);
    await createPendingWait(inner, waitId);
    await createReleasedTask(inner, rootId, "workflow", group);
    await first.start();
    await firstNetwork.publish(`workers.${group}`, executeMessage(rootId, 1));
    await waitForOperationalEvent(
      firstEvents,
      (event) => event.name === "handler_finished" && event.outcome === "suspended",
    );
    await first.stop();

    await settleWait(inner, waitId, "approved");

    const replacementEvents: WorkerOperationalEvent[] = [];
    const replacement = Worker.createLocal(inner, group, "pid-2", {
      operationalEvents: (event) => { replacementEvents.push(event); },
    });
    register(replacement);
    await replacement.start();
    await inner.publish(`workers.${group}`, executeMessage(rootId, 2));
    await vi.waitFor(async () => {
      expect((await readPromise(inner, rootId)).state).toBe("resolved");
    });
    await waitForOperationalEvent(
      replacementEvents,
      (event) => event.name === "handler_finished" && event.outcome === "completed",
    );

    expect(replacementEvents.some((event) => event.name === "wait_latency")).toBe(false);
    expect(replacementEvents).toContainEqual({
      name: "replay_performed",
      unit: "count",
      recordedSteps: 1,
      matched: true,
    });
    await replacement.stop();
  });
});
