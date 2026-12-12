import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  Handle,
  LocalNetwork,
  NatsNetwork,
  NetworkError,
  PromiseNamespace,
  ResultWaitTimeoutError,
  Worker,
  defaultCodec,
  workerSubject,
  type LocalWorkerOptions,
} from "../src/index.js";
import type {
  Network,
  NetworkRequestOptions,
  NetworkStatus,
  RequestEnvelope,
  ResponseEnvelope,
} from "../src/index.js";
import { VERSION } from "../src/wire.js";

const GROUP = "outage";
const SUBJECT = workerSubject(GROUP);
const HEAD = { corrId: "", version: "" };
const REASONS = new Set([
  "timeout",
  "connection_refused",
  "connection_error",
  "disconnected",
  "status_503",
  "status_5xx",
  "other",
]);
const OPERATIONS = new Set([
  "engine.info",
  "promise.create",
  "promise.get",
  "promise.register_callback",
  "promise.settle",
  "task.acquire",
  "task.create",
  "task.fulfill",
  "task.heartbeat",
  "task.release",
  "task.suspend",
  "other",
]);

function engineInfo<D, R>(env: RequestEnvelope<D>): ResponseEnvelope<R> {
  return {
    kind: env.kind,
    head: { corrId: "outage", status: 200, version: VERSION },
    data: {
      protocolVersion: "1",
      engineVersion: "test",
      instanceId: "outage",
      capabilities: ["engine.info.v1"],
      scope: "responding_instance",
    } as unknown as R,
  };
}

function statusError(status: number): Error {
  return Object.assign(new Error(`status ${status}`), { status });
}

class OutageNetwork implements Network {
  readonly inner = new LocalNetwork();
  readonly calls: Array<{ kind: string; at: number; data: unknown }> = [];
  readonly statusListeners = new Set<(status: NetworkStatus) => void>();
  requestUp = true;

  async send<D, R>(
    env: RequestEnvelope<D>,
    options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>> {
    this.calls.push({ kind: env.kind, at: Date.now(), data: env.data });
    if (!this.requestUp) throw new NetworkError(`${env.kind} request transport down`);
    if (env.kind === "engine.info") return engineInfo(env);
    return this.inner.send<D, R>(env, options);
  }

  async subscribe(subject: string, cb: (raw: Uint8Array) => void): Promise<() => void> {
    return this.inner.subscribe(subject, cb);
  }

  async publish(subject: string, data: Uint8Array): Promise<void> {
    await this.inner.publish(subject, data);
  }

  onStatus(listener: (status: NetworkStatus) => void): () => void {
    this.statusListeners.add(listener);
    return () => this.statusListeners.delete(listener);
  }

  emitStatus(status: NetworkStatus): void {
    for (const listener of [...this.statusListeners]) listener(status);
  }

  async close(): Promise<void> {
    await this.inner.close();
  }

  countKind(kind: string): number {
    return this.calls.filter((call) => call.kind === kind).length;
  }
}

class ReconnectNetwork implements Network {
  readonly calls: Array<{ kind: string; at: number }> = [];
  readonly statusListeners = new Set<(status: NetworkStatus) => void>();
  readonly subscribeTimes: number[] = [];
  failSubscribe = false;
  requestUp = true;

  async send<D, R>(
    env: RequestEnvelope<D>,
    _options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>> {
    this.calls.push({ kind: env.kind, at: Date.now() });
    if (!this.requestUp) throw new NetworkError("request transport down");
    if (env.kind === "engine.info") return engineInfo(env);
    throw statusError(404);
  }

  async subscribe(_subject: string, _cb: (raw: Uint8Array) => void): Promise<() => void> {
    this.subscribeTimes.push(Date.now());
    if (this.failSubscribe) throw new NetworkError("delivery transport down");
    return () => undefined;
  }

  async publish(): Promise<void> {}
  async close(): Promise<void> {}

  onStatus(listener: (status: NetworkStatus) => void): () => void {
    this.statusListeners.add(listener);
    return () => this.statusListeners.delete(listener);
  }

  emitStatus(status: NetworkStatus): void {
    for (const listener of [...this.statusListeners]) listener(status);
  }
}

interface LogEntry {
  level: "debug" | "info" | "warn" | "error";
  message: string;
}

function captureLogs(): LogEntry[] {
  const entries: LogEntry[] = [];
  for (const level of ["debug", "info", "warn", "error"] as const) {
    vi.spyOn(console, level).mockImplementation((...args: unknown[]) => {
      entries.push({ level, message: args.map((arg) => String(arg)).join(" ") });
    });
  }
  return entries;
}

function gate(): { promise: Promise<void>; open: () => void } {
  let open!: () => void;
  const promise = new Promise<void>((resolve) => {
    open = resolve;
  });
  return { promise, open };
}

function mulberry32(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let value = state;
    value = Math.imul(value ^ (value >>> 15), value | 1);
    value ^= value + Math.imul(value ^ (value >>> 7), value | 61);
    return ((value ^ (value >>> 14)) >>> 0) / 4294967296;
  };
}

async function createTask(
  network: Network,
  id: string,
  fnName: string,
  args: unknown[] = [],
): Promise<number> {
  const action = {
    kind: "promise.create",
    head: HEAD,
    data: {
      id,
      timeoutAt: Date.now() + 3_600_000,
      param: defaultCodec.encode(args),
      tags: {
        "workflow:fn": fnName,
        "workflow:target": `nats://${SUBJECT}`,
      },
    },
  };
  const response = await network.send<unknown, { task: { version: number } }>({
    kind: "task.create",
    head: HEAD,
    data: { pid: "creator", ttl: 30_000, action },
  });
  return response.data.task.version;
}

async function releaseTask(network: Network, id: string, version: number): Promise<void> {
  await network.send({
    kind: "task.release",
    head: HEAD,
    data: { id, version },
  });
}

async function startWorker(
  network: Network,
  handlers: Record<string, (...args: any[]) => unknown>,
  ttl = 1_000,
  opts: Partial<LocalWorkerOptions> = {},
): Promise<Worker> {
  const worker = Worker.createLocal(network, GROUP, "pid", {
    ttl,
    requiredCapabilities: ["engine.info.v1"],
    ...opts,
  });
  for (const [name, fn] of Object.entries(handlers)) {
    worker.register(name, fn as never);
  }
  await worker.start();
  return worker;
}

function countByKind(network: { calls: Array<{ kind: string }> }): Record<string, number> {
  const counts: Record<string, number> = {};
  for (const call of network.calls) counts[call.kind] = (counts[call.kind] ?? 0) + 1;
  return counts;
}

function messages(entries: LogEntry[], level: LogEntry["level"]): string[] {
  return entries.filter((entry) => entry.level === level).map((entry) => entry.message);
}

async function waitForPromiseState(
  network: Network,
  id: string,
  state: string,
): Promise<void> {
  for (let attempt = 0; attempt < 100; attempt++) {
    const response = await network.send<{ id: string }, { promise: { state: string } }>({
      kind: "promise.get",
      head: HEAD,
      data: { id },
    });
    if (response.data.promise.state === state) return;
    await vi.advanceTimersByTimeAsync(100);
  }
  throw new Error(`promise ${id} did not reach ${state}`);
}

interface WorkerInternals {
  requestOutageActive: boolean;
  requestOutageFailures: Map<string, number>;
  deliveryOutageActive: boolean;
  deliveryOutageFailures: Map<string, number>;
  recordRequestResult(
    reached: boolean,
    countsAsFirst: boolean,
    operation?: string,
    error?: unknown,
  ): void;
  noteRequestFailure(operation: string, error: unknown): void;
  resetOutageTracking(): void;
  runProbe(): Promise<void>;
}

function internals(worker: Worker): WorkerInternals {
  return worker as unknown as WorkerInternals;
}

beforeEach(() => {
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("worker outage traffic", () => {
  it.each([11, 29, 47])(
    "request outage probes are bounded and jittered",
    async (seed) => {
      vi.spyOn(Math, "random").mockImplementation(mulberry32(seed));
      const network = new OutageNetwork();
      const logs = captureLogs();
      const worker = await startWorker(network, { work: async () => "done" });
      logs.length = 0;
      network.calls.length = 0;

      network.requestUp = false;
      await vi.advanceTimersByTimeAsync(40_000);

      const probes = network.calls.filter((call) => call.kind === "promise.get");
      const spacing = probes
        .slice(1)
        .map((call, index) => call.at - probes[index]!.at);
      expect(probes.length).toBeGreaterThan(0);
      expect(probes.length).toBeLessThanOrEqual(40);
      for (const delay of spacing) {
        expect(delay).toBeGreaterThanOrEqual(1_000);
        expect(delay).toBeLessThan(2_000);
      }
      expect(new Set(spacing).size).toBeGreaterThan(1);
      expect(Math.max(...spacing) - Math.min(...spacing)).toBeGreaterThanOrEqual(200);
      expect(messages(logs, "warn")).toHaveLength(1);
      expect(messages(logs, "warn")[0]).toContain(
        "request transport unavailable operation=promise.get",
      );
      expect(messages(logs, "error")).toHaveLength(0);
      expect(messages(logs, "info")).toHaveLength(0);
      expect(vi.getTimerCount()).toBe(1);

      network.requestUp = true;
      await vi.advanceTimersByTimeAsync(2_000);
      expect(worker.readiness()).toEqual({ state: "healthy" });
      const recovery = messages(logs, "info");
      expect(recovery).toHaveLength(1);
      expect(recovery[0]).toMatch(
        /^\[worker\] request transport restored duration_ms=\d+ failures=promise\.get:\d+$/,
      );

      const firstCount = Number(/failures=promise\.get:(\d+)/.exec(recovery[0]!)![1]);
      logs.length = 0;
      network.requestUp = false;
      await vi.advanceTimersByTimeAsync(1_500);
      network.requestUp = true;
      await vi.advanceTimersByTimeAsync(2_000);
      const second = messages(logs, "info");
      expect(second).toHaveLength(1);
      const secondCount = Number(/failures=promise\.get:(\d+)/.exec(second[0]!)![1]);
      expect(secondCount).toBeLessThan(firstCount);
      expect(internals(worker).requestOutageFailures.size).toBe(0);

      await worker.stop();
    },
  );

  it("request outage with one settling task writes once and spends no retry", async () => {
    const network = new OutageNetwork();
    const logs = captureLogs();
    const entered = gate();
    const release = gate();
    const worker = await startWorker(network, {
      settle: async () => {
        entered.open();
        await release.promise;
        return "done";
      },
    });
    const version = await createTask(network, "one-settle", "settle", ["one-settle"]);
    await releaseTask(network, "one-settle", version);
    await vi.advanceTimersByTimeAsync(0);
    await entered.promise;

    network.requestUp = false;
    network.calls.length = 0;
    logs.length = 0;
    await vi.advanceTimersByTimeAsync(1_100);
    release.open();
    await vi.advanceTimersByTimeAsync(0);
    await vi.advanceTimersByTimeAsync(100);

    const counts = countByKind(network);
    expect(counts["task.heartbeat"]).toBe(1);
    expect(counts["task.fulfill"]).toBe(1);
    expect(counts["task.release"]).toBe(1);
    expect(counts["promise.get"]).toBe(1);
    expect(worker.retryAttempt("one-settle")).toBe(0);
    expect(messages(logs, "warn")).toHaveLength(1);
    expect(messages(logs, "warn")[0]).toContain(
      "next=keep lease renewal on the TTL cadence",
    );
    expect(messages(logs, "error")).toHaveLength(0);
    expect(messages(logs, "debug")).toHaveLength(1);

    await worker.stop();
  });

  it("request outage with one stepping task writes once and spends no retry", async () => {
    const network = new OutageNetwork();
    const logs = captureLogs();
    const entered = gate();
    const release = gate();
    const worker = await startWorker(network, {
      step: function* (ctx: any) {
        const gateStep = async () => {
          entered.open();
          await release.promise;
          return "gate";
        };
        const childStep = async () => "child";
        yield* ctx.step(gateStep);
        yield* ctx.step(childStep);
        return "done";
      },
    });
    const version = await createTask(network, "one-step", "step", ["one-step"]);
    await releaseTask(network, "one-step", version);
    await vi.advanceTimersByTimeAsync(0);
    await entered.promise;

    network.requestUp = false;
    network.calls.length = 0;
    logs.length = 0;
    await vi.advanceTimersByTimeAsync(1_100);
    release.open();
    await vi.advanceTimersByTimeAsync(0);
    await vi.advanceTimersByTimeAsync(100);

    const counts = countByKind(network);
    expect(counts["task.heartbeat"]).toBe(1);
    expect(counts["promise.settle"]).toBe(1);
    expect(counts["task.release"]).toBe(1);
    expect(counts["task.fulfill"]).toBeUndefined();
    expect(worker.retryAttempt("one-step")).toBe(0);
    expect(messages(logs, "warn")).toHaveLength(1);
    expect(messages(logs, "error")).toHaveLength(0);
    expect(messages(logs, "debug")).toHaveLength(1);

    await worker.stop();
  });

  it("request outage with twenty mixed tasks stays bounded", async () => {
    const network = new OutageNetwork();
    const logs = captureLogs();
    const gates = new Map<string, { entered: ReturnType<typeof gate>; release: ReturnType<typeof gate> }>();
    for (let index = 0; index < 20; index++) {
      gates.set(`mixed-${index}`, { entered: gate(), release: gate() });
    }
    const settle = async (_ctx: unknown, id: unknown) => {
      const pair = gates.get(String(id))!;
      pair.entered.open();
      await pair.release.promise;
      return id;
    };
    const step = function* (ctx: any) {
      const id = String(ctx.corrId);
      const pair = gates.get(id)!;
      const gateStep = async () => {
        pair.entered.open();
        await pair.release.promise;
        return "gate";
      };
      const childStep = async () => "child";
      yield* ctx.step(gateStep);
      yield* ctx.step(childStep);
      return id;
    };
    const worker = await startWorker(network, { settle, step });

    for (let index = 0; index < 20; index++) {
      const id = `mixed-${index}`;
      const fn = index % 2 === 0 ? "settle" : "step";
      const version = await createTask(network, id, fn, [id]);
      await releaseTask(network, id, version);
      await vi.advanceTimersByTimeAsync(0);
      await gates.get(id)!.entered.promise;
    }

    network.requestUp = false;
    network.calls.length = 0;
    logs.length = 0;
    await vi.advanceTimersByTimeAsync(2_200);
    const heartbeatTimes = new Map<string, number[]>();
    for (const call of network.calls) {
      if (call.kind !== "task.heartbeat") continue;
      const data = call.data as { tasks: Array<{ id: string }> };
      const id = data.tasks[0]!.id;
      const times = heartbeatTimes.get(id) ?? [];
      times.push(call.at);
      heartbeatTimes.set(id, times);
    }
    for (const times of heartbeatTimes.values()) {
      const spacing = times.slice(1).map((at, index) => at - times[index]!);
      for (const delay of spacing) {
        expect(delay).toBeGreaterThanOrEqual(900);
        expect(delay).toBeLessThanOrEqual(1_100);
      }
    }
    for (const pair of gates.values()) pair.release.open();
    await vi.advanceTimersByTimeAsync(0);
    await vi.advanceTimersByTimeAsync(100);

    const counts = countByKind(network);
    expect(counts["task.heartbeat"]).toBeGreaterThanOrEqual(40);
    expect(counts["task.heartbeat"]).toBeLessThanOrEqual(60);
    expect(new Set(heartbeatTimes).size).toBeGreaterThan(1);
    expect(counts["task.fulfill"]).toBe(10);
    expect(counts["promise.settle"]).toBe(10);
    expect(counts["task.release"]).toBe(20);
    for (let index = 0; index < 20; index++) {
      expect(worker.retryAttempt(`mixed-${index}`)).toBe(0);
    }
    expect(messages(logs, "warn")).toHaveLength(1);
    expect(messages(logs, "error")).toHaveLength(0);
    expect(messages(logs, "debug")).toHaveLength(20);
    const retained = worker as unknown as {
      inFlight: Map<string, unknown>;
      pendingHeartbeats: Set<unknown>;
      heldDeliveries: Set<unknown>;
      activeDeliveries: Set<unknown>;
      blockedDeliveries: Map<string, unknown>;
      attemptCounts: Map<string, unknown>;
      admissionWaiters: unknown[];
    };
    expect(retained.inFlight.size).toBe(0);
    expect(retained.pendingHeartbeats.size).toBe(0);
    expect(retained.heldDeliveries.size).toBe(0);
    expect(retained.activeDeliveries.size).toBe(0);
    expect(retained.blockedDeliveries.size).toBe(0);
    expect(retained.attemptCounts.size).toBe(0);
    expect(retained.admissionWaiters).toHaveLength(0);

    await worker.stop();
  });

  it.each([3, 17, 83])(
    "delivery resubscribe is bounded, jittered, and logged once",
    async (seed) => {
      vi.spyOn(Math, "random").mockImplementation(mulberry32(seed));
      const network = new ReconnectNetwork();
      const logs = captureLogs();
      const dial = vi
        .spyOn(NatsNetwork, "connect")
        .mockResolvedValue(network as unknown as NatsNetwork);
      const worker = await Worker.connect({
        url: "nats://outage",
        group: GROUP,
        pid: "pid",
        ttl: 120_000,
        requiredCapabilities: ["engine.info.v1"],
      });
      worker.register("work", async () => "done");
      await worker.start();
      logs.length = 0;
      network.calls.length = 0;
      network.subscribeTimes.length = 0;
      network.failSubscribe = true;

      network.emitStatus({ type: "close" });
      await vi.advanceTimersByTimeAsync(30_000);

      const attempts = network.subscribeTimes.length;
      expect(attempts).toBeGreaterThan(0);
      expect(attempts).toBeLessThanOrEqual(16);
      const spacing = network.subscribeTimes
        .slice(1)
        .map((at, index) => at - network.subscribeTimes[index]!);
      const nominal = [500, 1_000, 2_000, 4_000, 5_000];
      let sawJitter = false;
      for (const [index, delay] of spacing.entries()) {
        const ceiling = nominal[Math.min(index, nominal.length - 1)]!;
        expect(delay).toBeGreaterThanOrEqual(Math.ceil(ceiling / 2));
        expect(delay).toBeLessThanOrEqual(ceiling);
        if (delay < ceiling) sawJitter = true;
      }
      expect(sawJitter).toBe(true);
      expect(new Set(spacing).size).toBeGreaterThan(1);
      expect(network.calls).toHaveLength(0);
      expect(messages(logs, "warn")).toHaveLength(1);
      expect(messages(logs, "warn")[0]).toContain(
        "delivery transport unavailable operation=connect",
      );
      expect(messages(logs, "error")).toHaveLength(0);
      expect(messages(logs, "info")).toHaveLength(0);
      expect(vi.getTimerCount()).toBe(2);

      network.failSubscribe = false;
      await vi.advanceTimersByTimeAsync(5_000);
      expect(worker.readiness()).toEqual({ state: "healthy" });
      const recovery = messages(logs, "info");
      expect(recovery).toHaveLength(1);
      expect(recovery[0]).toMatch(
        /^\[worker\] delivery transport restored duration_ms=\d+ failures=subscribe:\d+$/,
      );
      expect(dial).toHaveBeenCalled();

      await worker.stop();
    },
  );

  it("both transports down produce one start line each and recover on the same worker", async () => {
    const network = new OutageNetwork();
    const logs = captureLogs();
    const worker = await startWorker(network, { work: async () => "done" });
    logs.length = 0;
    network.calls.length = 0;

    network.requestUp = false;
    network.emitStatus({ type: "disconnect" });
    await vi.advanceTimersByTimeAsync(2_000);
    expect(messages(logs, "warn")).toHaveLength(2);
    expect(messages(logs, "warn").some((line) => line.includes("request transport unavailable"))).toBe(true);
    expect(messages(logs, "warn").some((line) => line.includes("delivery transport unavailable"))).toBe(true);

    network.requestUp = true;
    await vi.advanceTimersByTimeAsync(2_000);
    expect(messages(logs, "info").some((line) => line.includes("request transport restored"))).toBe(true);

    network.emitStatus({ type: "reconnect" });
    await vi.advanceTimersByTimeAsync(0);
    expect(messages(logs, "info").some((line) => line.includes("delivery transport restored"))).toBe(true);
    expect(worker.readiness()).toEqual({ state: "healthy" });

    const version = await createTask(network, "after-recovery", "work");
    await releaseTask(network, "after-recovery", version);
    await waitForPromiseState(network, "after-recovery", "resolved");
    expect(messages(logs, "info")).toHaveLength(2);

    await worker.stop();
  });

  it("does not summarize delivery recovery on a stale reconnect", async () => {
    const network = new ReconnectNetwork();
    const logs = captureLogs();
    vi.spyOn(NatsNetwork, "connect").mockResolvedValue(network as unknown as NatsNetwork);
    const worker = await Worker.connect({
      url: "nats://outage",
      group: GROUP,
      pid: "pid",
      ttl: 120_000,
      requiredCapabilities: ["engine.info.v1"],
    });
    worker.register("work", async () => "done");
    await worker.start();
    logs.length = 0;
    network.failSubscribe = true;
    network.emitStatus({ type: "close" });
    await vi.advanceTimersByTimeAsync(300);
    expect(messages(logs, "warn")).toHaveLength(1);

    network.emitStatus({ type: "reconnect" });
    await vi.advanceTimersByTimeAsync(0);
    expect(messages(logs, "info")).toHaveLength(0);

    network.failSubscribe = false;
    await vi.advanceTimersByTimeAsync(5_000);
    expect(messages(logs, "info")).toHaveLength(1);
    expect(messages(logs, "info")[0]).toContain("delivery transport restored");

    await worker.stop();
  });

  it("an immediately failing reconnect loop yields to a timer", async () => {
    const first = new ReconnectNetwork();
    captureLogs();
    const dial = vi
      .spyOn(NatsNetwork, "connect")
      .mockResolvedValueOnce(first as unknown as NatsNetwork)
      .mockRejectedValue(new NetworkError("connect failed immediately"));
    const worker = await Worker.connect({
      url: "nats://outage",
      group: GROUP,
      pid: "pid",
      ttl: 120_000,
      requiredCapabilities: ["engine.info.v1"],
    });
    await worker.start();
    first.emitStatus({ type: "close" });

    for (let elapsed = 0; elapsed < 30_000; elapsed += 100) {
      await vi.advanceTimersByTimeAsync(100);
    }
    expect(dial.mock.calls.length).toBeGreaterThan(3);
    expect(dial.mock.calls.length).toBeLessThanOrEqual(16);
    expect(vi.getTimerCount()).toBe(2);

    await worker.stop();
  });

  it("outage operation and reason vocabularies are bounded", () => {
    const network = new OutageNetwork();
    const logs = captureLogs();
    const worker = Worker.createLocal(network, GROUP, "pid");
    const state = internals(worker);
    state.resetOutageTracking();

    for (let index = 0; index < 200; index++) {
      state.recordRequestResult(false, true, `unbounded.${index}`, statusError(503));
    }
    expect(state.requestOutageActive).toBe(true);
    expect(state.requestOutageFailures.size).toBeLessThanOrEqual(OPERATIONS.size);
    for (const operation of state.requestOutageFailures.keys()) {
      expect(OPERATIONS.has(operation)).toBe(true);
    }
    const start = messages(logs, "warn")[0]!;
    const reason = /reason=([a-z0-9_]+)/.exec(start)![1]!;
    expect(REASONS.has(reason)).toBe(true);
    expect(start).not.toContain("unbounded.");
  });

  it("start resets outage state", async () => {
    const network = new OutageNetwork();
    const worker = await startWorker(
      network,
      { work: async () => "done" },
      1_000,
      { discoveryRetry: false },
    );
    const state = internals(worker);
    state.noteRequestFailure("promise.get", new NetworkError("down"));
    expect(state.requestOutageActive).toBe(true);
    expect(state.requestOutageFailures.size).toBeGreaterThan(0);

    network.requestUp = false;
    await expect(worker.start()).rejects.toThrow("engine discovery unavailable");
    expect(state.requestOutageFailures.get("promise.get")).toBeUndefined();
    expect(state.requestOutageFailures.get("engine.info")).toBe(1);
    expect(state.deliveryOutageActive).toBe(false);
    expect(state.deliveryOutageFailures.size).toBe(0);

    await worker.stop();
  });

  it("failure reasons use a fixed vocabulary and never include raw errors", () => {
    const network = new OutageNetwork();
    const worker = Worker.createLocal(network, GROUP, "pid");
    const state = internals(worker);
    const cases: Array<[unknown, string]> = [
      [new NetworkError("request timed out"), "timeout"],
      [new NetworkError("connect ECONNREFUSED"), "connection_refused"],
      [statusError(503), "status_503"],
      [statusError(500), "status_5xx"],
      [new Error("secret-token"), "other"],
    ];

    for (const [error, expected] of cases) {
      const logs = captureLogs();
      state.resetOutageTracking();
      state.noteRequestFailure("promise.get", error);
      const line = messages(logs, "warn")[0]!;
      expect(line).toContain(`reason=${expected}`);
      expect(line).not.toContain("secret-token");
      vi.restoreAllMocks();
    }
  });
});

class WaitNetwork implements Network {
  promise: {
    id: string;
    state: string;
    param: Record<string, unknown>;
    value: unknown;
    tags: Record<string, string>;
    timeoutAt: number;
    createdAt: number;
  };
  requestUp = true;
  pollUp = true;
  notificationUp = true;
  registrationUp = true;
  pollFailure: unknown = undefined;
  activeSubscriptions = 0;
  readonly listenerAddresses: string[] = [];
  readonly mutations: string[] = [];

  constructor(id: string) {
    this.promise = {
      id,
      state: "pending",
      param: {},
      value: {},
      tags: { "workflow:external": "true" },
      timeoutAt: Number.MAX_SAFE_INTEGER,
      createdAt: 0,
    };
  }

  async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    if (env.kind === "promise.get") {
      if (!this.requestUp || !this.pollUp) throw new NetworkError("request transport down");
      if (this.pollFailure !== undefined) throw this.pollFailure;
      return {
        kind: env.kind,
        head: { corrId: "", status: 200, version: VERSION },
        data: { promise: this.promise } as R,
      };
    }
    if (env.kind === "promise.register_listener") {
      if (!this.requestUp) throw new NetworkError("request transport down");
      if (!this.registrationUp) throw new NetworkError("listener registration down");
      const data = env.data as { address: string };
      this.listenerAddresses.push(data.address);
      return {
        kind: env.kind,
        head: { corrId: "", status: 200, version: VERSION },
        data: { promise: this.promise } as R,
      };
    }
    this.mutations.push(env.kind);
    throw new Error(`unexpected ${env.kind}`);
  }

  async subscribe(): Promise<() => void> {
    if (!this.notificationUp) throw new NetworkError("notification path down");
    this.activeSubscriptions++;
    let active = true;
    return () => {
      if (!active) return;
      active = false;
      this.activeSubscriptions--;
    };
  }

  async publish(): Promise<void> {}
  async close(): Promise<void> {}

  resolve(value: unknown): void {
    this.promise = {
      ...this.promise,
      state: "resolved",
      value: defaultCodec.encode(value),
    };
  }

  reject(): void {
    this.promise = { ...this.promise, state: "rejected", value: { headers: {} } };
  }
}

function waitHandle(network: WaitNetwork): Handle<unknown> {
  return new Handle(
    network.promise.id,
    new PromiseNamespace(network, defaultCodec),
    defaultCodec,
    network,
  );
}

describe("caller result waits", () => {
  it("uses one deadline across transport failures and leaves the run pending", async () => {
    const network = new WaitNetwork("pending-run");
    const handle = waitHandle(network);
    network.pollUp = false;

    let failure: unknown;
    const waiting = handle.result({ timeoutMs: 250 }).catch((error: unknown) => {
      failure = error;
    });
    await vi.advanceTimersByTimeAsync(249);
    expect(failure).toBeUndefined();
    await vi.advanceTimersByTimeAsync(1);
    await waiting;

    expect(failure).toBeInstanceOf(ResultWaitTimeoutError);
    const timeout = failure as ResultWaitTimeoutError;
    expect(timeout.promiseId).toBe("pending-run");
    expect(timeout.timeoutMs).toBe(250);
    expect(timeout.firstError).toBeInstanceOf(NetworkError);
    expect(network.promise.state).toBe("pending");
    expect(network.mutations).toHaveLength(0);

    // The engine can settle the run while the caller cannot read it.
    network.resolve("done");
    network.pollUp = true;
    const later = handle.result({ timeoutMs: 500 });
    await vi.advanceTimersByTimeAsync(0);
    await expect(later).resolves.toBe("done");
    expect(vi.getTimerCount()).toBe(0);
  });

  it("keeps polling through request path rejections until the deadline", async () => {
    // A gateway in front of the engine can answer 401, 403, 408 or 429 while
    // the engine itself is fine, so these must not end the wait early.
    for (const status of [401, 403, 408, 429]) {
      const network = new WaitNetwork(`path-${status}`);
      const handle = waitHandle(network);
      const rejection = Object.assign(new Error(`gateway answered ${status}`), { status });
      network.pollFailure = rejection;

      let failure: unknown;
      const waiting = handle.result({ timeoutMs: 1_000 }).catch((error: unknown) => {
        failure = error;
      });
      await vi.advanceTimersByTimeAsync(999);
      expect(failure).toBeUndefined();
      await vi.advanceTimersByTimeAsync(1);
      await waiting;

      expect(failure).toBeInstanceOf(ResultWaitTimeoutError);
      expect((failure as ResultWaitTimeoutError).firstError).toBe(rejection);
      expect(network.promise.state).toBe("pending");
      expect(network.mutations).toHaveLength(0);
      expect(vi.getTimerCount()).toBe(0);
    }
  });

  it("a zero deadline leaves the run pending", async () => {
    const network = new WaitNetwork("zero-deadline");
    const handle = waitHandle(network);

    const waiting = handle.result({ timeoutMs: 0 }).catch((error: unknown) => error);
    await vi.advanceTimersByTimeAsync(0);
    const failure = await waiting;
    expect(failure).toBeInstanceOf(ResultWaitTimeoutError);
    expect((failure as ResultWaitTimeoutError).timeoutMs).toBe(0);
    expect(network.promise.state).toBe("pending");
    expect(network.mutations).toHaveLength(0);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("falls back to polling when only the notification path is down", async () => {
    const network = new WaitNetwork("notification-down");
    const handle = waitHandle(network);
    network.notificationUp = false;

    const waiting = handle.result({ timeoutMs: 2_000 });
    await vi.advanceTimersByTimeAsync(600);
    network.resolve("polled");
    await vi.advanceTimersByTimeAsync(1_000);
    await expect(waiting).resolves.toBe("polled");
    expect(network.activeSubscriptions).toBe(0);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("remembers a notification path failure when the deadline expires", async () => {
    const network = new WaitNetwork("notification-down-at-deadline");
    const handle = waitHandle(network);
    network.notificationUp = false;

    const waiting = handle.result({ timeoutMs: 100 }).catch((error: unknown) => error);
    await vi.advanceTimersByTimeAsync(100);
    const failure = await waiting;
    expect(failure).toBeInstanceOf(ResultWaitTimeoutError);
    expect((failure as ResultWaitTimeoutError).firstError).toBeInstanceOf(NetworkError);
  });

  it("remembers a listener registration failure when the deadline expires", async () => {
    const network = new WaitNetwork("registration-down-at-deadline");
    const handle = waitHandle(network);
    network.registrationUp = false;

    const waiting = handle.result({ timeoutMs: 100 }).catch((error: unknown) => error);
    await vi.advanceTimersByTimeAsync(100);
    const failure = await waiting;
    expect(failure).toBeInstanceOf(ResultWaitTimeoutError);
    expect((failure as ResultWaitTimeoutError).firstError).toBeInstanceOf(NetworkError);
  });

  it("raises a stored rejection before the deadline", async () => {
    const network = new WaitNetwork("rejected-run");
    const handle = waitHandle(network);
    network.reject();

    const waiting = handle.result({ timeoutMs: 5_000 }).catch((error: unknown) => error);
    await vi.advanceTimersByTimeAsync(0);
    const failure = await waiting;
    expect(String(failure)).toContain('settled with state "rejected"');
    expect(failure).not.toBeInstanceOf(ResultWaitTimeoutError);
  });

  it("reuses one listener address per client and promise and leaves no residue", async () => {
    const inner = new LocalNetwork();
    const addresses: string[] = [];
    let activeSubscriptions = 0;
    const network: Network = {
      send: (env, options) => {
        if (env.kind === "promise.register_listener") {
          addresses.push((env.data as { address: string }).address);
        }
        return inner.send(env, options);
      },
      subscribe: async (subject, cb) => {
        activeSubscriptions++;
        const unsubscribe = await inner.subscribe(subject, cb);
        let active = true;
        return () => {
          if (!active) return;
          active = false;
          activeSubscriptions--;
          unsubscribe();
        };
      },
      publish: (subject, data) => inner.publish(subject, data),
      close: () => inner.close(),
    };
    await inner.send({
      kind: "promise.create",
      head: HEAD,
      data: {
        id: "stable-listener",
        timeoutAt: Number.MAX_SAFE_INTEGER,
        param: { headers: {}, data: "" },
        tags: { "workflow:external": "true" },
      },
    });
    const promises = new PromiseNamespace(network, defaultCodec);
    const handle = new Handle("stable-listener", promises, defaultCodec, network);

    for (let index = 0; index < 1_000; index++) {
      const waiting = handle.result({ timeoutMs: 20 }).catch(() => undefined);
      await vi.advanceTimersByTimeAsync(20);
      await waiting;
    }

    expect(new Set(addresses).size).toBe(1);
    const listeners = (inner as unknown as { listeners: Map<string, string[]> }).listeners;
    expect(listeners.get("stable-listener")).toEqual([addresses[0]]);
    expect(activeSubscriptions).toBe(0);
    expect(vi.getTimerCount()).toBe(0);

    const otherPromise = new Handle("stable-listener", promises, defaultCodec, network);
    const otherClient = new Handle(
      "stable-listener",
      new PromiseNamespace(network, defaultCodec),
      defaultCodec,
      network,
    );
    const otherId = new Handle("other-run", promises, defaultCodec, network);
    const addressOf = async (target: Handle<unknown>): Promise<string> => {
      const before = addresses.length;
      const waiting = target.result({ timeoutMs: 20 }).catch(() => undefined);
      await vi.advanceTimersByTimeAsync(20);
      await waiting;
      return addresses[before]!;
    };
    expect(await addressOf(otherPromise)).toBe(addresses[0]);
    expect(await addressOf(otherClient)).not.toBe(addresses[0]);
    expect(await addressOf(otherId)).not.toBe(addresses[0]);
  });

  it("rejects an invalid caller deadline", async () => {
    const network = new WaitNetwork("invalid-timeout");
    const handle = waitHandle(network);
    await expect(handle.result({ timeoutMs: -1 })).rejects.toThrow(RangeError);
  });
});
