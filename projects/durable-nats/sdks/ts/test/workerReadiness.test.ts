import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { defaultCodec } from "../src/codec.js";
import { NetworkError } from "../src/errors.js";
import type {
  Network,
  NetworkRequestOptions,
  NetworkStatus,
} from "../src/network.js";
import { LocalNetwork, NatsNetwork } from "../src/network.js";
import { Worker, type WorkerReadiness } from "../src/worker.js";
import { VERSION } from "../src/wire.js";
import type { RequestEnvelope, ResponseEnvelope } from "../src/wire.js";

const HEAD = { corrId: "", version: "" };
const GROUP = "readiness";
const SUBJECT = `workers.${GROUP}`;

type SendHandler = <D, R>(
  env: RequestEnvelope<D>,
  options?: NetworkRequestOptions,
) => Promise<ResponseEnvelope<R>>;

function statusError(status: number): Error {
  return Object.assign(new Error(`status ${status}`), { status });
}

function engineInfoResponse<D, R>(
  env: RequestEnvelope<D>,
  capabilities: string[] = ["engine.info.v1"],
): ResponseEnvelope<R> {
  return {
    kind: env.kind,
    head: { corrId: "readiness", status: 200, version: VERSION },
    data: {
      protocolVersion: "1",
      engineVersion: "test",
      instanceId: "instance",
      capabilities,
      scope: "responding_instance",
    } as unknown as R,
  };
}

function defaultSend<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
  if (env.kind === "engine.info") return Promise.resolve(engineInfoResponse(env));
  return Promise.reject(statusError(404));
}

class FakeNetwork implements Network {
  readonly calls: Array<{ kind: string; at: number }> = [];
  readonly subscriptions = new Map<string, Set<(raw: Uint8Array) => void>>();
  readonly statusListeners = new Set<(status: NetworkStatus) => void>();
  sendHandler: SendHandler | undefined;
  closed = false;
  closeCalls = 0;
  private readonly inner: LocalNetwork | undefined;

  constructor(options: { inner?: LocalNetwork; send?: SendHandler } = {}) {
    this.inner = options.inner;
    this.sendHandler = options.send;
  }

  send<D, R>(
    env: RequestEnvelope<D>,
    options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>> {
    this.calls.push({ kind: env.kind, at: Date.now() });
    if (this.sendHandler) return this.sendHandler(env, options);
    if (this.inner) return this.inner.send<D, R>(env);
    return defaultSend(env);
  }

  async subscribe(subject: string, cb: (raw: Uint8Array) => void): Promise<() => void> {
    if (this.closed) throw new NetworkError("connection closed");
    const callbacks = this.subscriptions.get(subject) ?? new Set<(raw: Uint8Array) => void>();
    callbacks.add(cb);
    this.subscriptions.set(subject, callbacks);
    const innerUnsubscribe = this.inner
      ? await this.inner.subscribe(subject, cb)
      : undefined;
    let active = true;
    return () => {
      if (!active) return;
      active = false;
      callbacks.delete(cb);
      if (callbacks.size === 0) this.subscriptions.delete(subject);
      innerUnsubscribe?.();
    };
  }

  async publish(subject: string, data: Uint8Array): Promise<void> {
    if (this.closed) throw new NetworkError("connection closed");
    if (this.inner) return this.inner.publish(subject, data);
    for (const callback of [...(this.subscriptions.get(subject) ?? [])]) {
      callback(data);
    }
  }

  onStatus(listener: (status: NetworkStatus) => void): () => void {
    this.statusListeners.add(listener);
    return () => {
      this.statusListeners.delete(listener);
    };
  }

  isClosed(): boolean {
    return this.closed;
  }

  async close(): Promise<void> {
    if (this.closed) return;
    this.closed = true;
    this.closeCalls++;
    this.emitStatus({ type: "close" });
    this.subscriptions.clear();
    await this.inner?.close();
  }

  emitStatus(status: NetworkStatus): void {
    for (const listener of [...this.statusListeners]) listener(status);
  }

  subscriptionCount(subject: string): number {
    return this.subscriptions.get(subject)?.size ?? 0;
  }

  captured(subject: string): (raw: Uint8Array) => void {
    const callback = [...(this.subscriptions.get(subject) ?? [])][0];
    if (!callback) throw new Error(`no subscription for ${subject}`);
    return callback;
  }

  countKind(kind: string): number {
    return this.calls.filter((call) => call.kind === kind).length;
  }
}

function executeMessage(id: string, version: number): Uint8Array {
  return new TextEncoder().encode(JSON.stringify({
    kind: "execute",
    head: { serverUrl: "" },
    data: { task: { id, version } },
  }));
}

function deferred<T = void>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((complete) => {
    resolve = complete;
  });
  return { promise, resolve };
}

function flushEventLoop(): Promise<void> {
  return new Promise((resolve) => setImmediate(resolve));
}

async function createReleasedTask(
  network: Network,
  id: string,
  functionName: string,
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
        "workflow:target": SUBJECT,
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

async function startHealthy(network: Network): Promise<Worker> {
  const worker = Worker.createLocal(network, GROUP, "pid", {
    ttl: 1_000,
    requiredCapabilities: ["engine.info.v1"],
  });
  worker.register("__legacy__", () => undefined);
  await worker.start();
  expect(worker.readiness()).toEqual({ state: "healthy" });
  return worker;
}

function registerLegacy(worker: Worker): void {
  worker.register("__legacy__", () => undefined);
}

function probeCalls(network: FakeNetwork): number {
  return network.countKind("promise.get");
}

/**
 * Internal readiness state and methods, for the guards that are only a
 * second line of defense behind a public gate. Public behavior is asserted
 * wherever a caller can observe the rule.
 */
interface WorkerInternals {
  started: boolean;
  hasSubscribedOnce: boolean;
  subscriptionActive: boolean;
  deliveryConnected: boolean;
  closedReason: string | undefined;
  stopRequested: boolean;
  requestAvailable: boolean;
  hasRequestResult: boolean;
  lastRequestResultAt: number;
  probeInFlight: boolean;
  runProbe(): Promise<void>;
  onProbeTick(): void;
  scheduleOwnedReconnect(): void;
  reconnectOwned(): Promise<void>;
}

function internals(worker: Worker): WorkerInternals {
  return worker as unknown as WorkerInternals;
}

function pendingRejection(): {
  promise: Promise<never>;
  reject: (error: unknown) => void;
} {
  let reject!: (error: unknown) => void;
  const promise = new Promise<never>((_, fail) => {
    reject = fail;
  });
  return { promise, reject };
}

beforeEach(() => {
  // Pin the lower jitter bound so existing cadence assertions stay exact.
  vi.spyOn(Math, "random").mockReturnValue(0);
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("worker readiness", () => {
  it("reports startup before start and while no request result exists", async () => {
    const unstarted = Worker.createLocal(new FakeNetwork(), GROUP, "pid");
    const before = unstarted.readiness();
    expect(before).toEqual({ state: "startup" });
    expect(unstarted.readiness()).toEqual(before);

    const network = new FakeNetwork();
    const worker = Worker.createLocal(network, GROUP, "pid");
    await worker.start();
    const calls = network.calls.length;
    expect(worker.readiness()).toEqual({ state: "startup" });
    expect(worker.readiness()).toEqual({ state: "startup" });
    expect(network.calls.length).toBe(calls);
    await worker.stop();
  });

  it("reports healthy when the subscription is active and the last request succeeded", async () => {
    const network = new FakeNetwork();
    const worker = await startHealthy(network);
    await worker.stop();
  });

  it("reports degraded(delivery) on disconnect and healthy after reconnect", async () => {
    const network = new FakeNetwork();
    const worker = await startHealthy(network);

    network.emitStatus({ type: "disconnect" });
    expect(worker.readiness()).toEqual({ state: "degraded", transport: "delivery" });
    network.emitStatus({ type: "reconnecting" });
    expect(worker.readiness()).toEqual({ state: "degraded", transport: "delivery" });
    network.emitStatus({ type: "reconnect" });
    expect(worker.readiness()).toEqual({ state: "healthy" });

    await worker.stop();
  });

  it("reports degraded(request) when only the request transport fails", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    const worker = await startHealthy(network);

    network.sendHandler = (env) => {
      if (env.kind === "engine.info") return Promise.resolve(engineInfoResponse(env));
      return Promise.reject(new NetworkError("request transport down"));
    };
    await vi.advanceTimersByTimeAsync(1_000);
    expect(worker.readiness()).toEqual({ state: "degraded", transport: "request" });

    network.sendHandler = undefined;
    await vi.advanceTimersByTimeAsync(1_000);
    expect(worker.readiness()).toEqual({ state: "healthy" });

    await worker.stop();
  });

  it("prefers delivery when both transports are down, then reports request", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    const worker = await startHealthy(network);

    network.sendHandler = (env) => {
      if (env.kind === "engine.info") return Promise.resolve(engineInfoResponse(env));
      return Promise.reject(new NetworkError("request transport down"));
    };
    network.emitStatus({ type: "disconnect" });
    await vi.advanceTimersByTimeAsync(1_000);
    expect(probeCalls(network)).toBeGreaterThan(0);
    expect(worker.readiness()).toEqual({ state: "degraded", transport: "delivery" });

    network.emitStatus({ type: "reconnect" });
    await vi.advanceTimersByTimeAsync(1_000);
    expect(worker.readiness()).toEqual({ state: "degraded", transport: "request" });

    network.sendHandler = undefined;
    await vi.advanceTimersByTimeAsync(1_000);
    expect(worker.readiness()).toEqual({ state: "healthy" });

    await worker.stop();
  });

  it("observes normal request results without waiting for a liveness probe", async () => {
    const inner = new LocalNetwork();
    let failAcquire = true;
    const network = new FakeNetwork({
      inner,
      send: (env) => {
        if (env.kind === "engine.info") return Promise.resolve(engineInfoResponse(env));
        if (env.kind === "task.acquire" && failAcquire) {
          return Promise.reject(new NetworkError("request transport down"));
        }
        return inner.send(env);
      },
    });
    const worker = Worker.createLocal(network, GROUP, "pid", {
      ttl: 60_000,
      requiredCapabilities: ["engine.info.v1"],
    });
    worker.register("work", async () => "done");
    await worker.start();
    expect(worker.readiness()).toEqual({ state: "healthy" });

    await createReleasedTask(network, "observed-request", "work");
    await network.publish(SUBJECT, executeMessage("observed-request", 1));
    await vi.waitFor(() => {
      expect(worker.readiness()).toEqual({ state: "degraded", transport: "request" });
    }, { timeout: 1_000, interval: 10 });

    failAcquire = false;
    await network.publish(SUBJECT, executeMessage("observed-request", 1));
    await vi.waitFor(() => {
      expect(worker.readiness()).toEqual({ state: "healthy" });
    }, { timeout: 1_000, interval: 10 });

    await worker.stop();
  });

  it("reports draining with the active attempt count and does not start new deliveries", async () => {
    const network = new FakeNetwork({ inner: new LocalNetwork() });
    const worker = Worker.createLocal(network, GROUP, "pid");
    const entered = deferred();
    const release = deferred();
    let handlerCalls = 0;

    worker.register("slow", async () => {
      handlerCalls++;
      entered.resolve();
      await release.promise;
      return "done";
    });
    await worker.start();
    await createReleasedTask(network, "drain-1", "slow");
    const captured = network.captured(SUBJECT);
    network.publish(SUBJECT, executeMessage("drain-1", 1));
    await entered.promise;

    const stopping = worker.stop({ timeoutMs: 5_000 });
    expect(worker.readiness()).toEqual({ state: "draining", active: 1 });

    await createReleasedTask(network, "drain-2", "slow");
    captured(executeMessage("drain-2", 1));
    await flushEventLoop();
    expect(handlerCalls).toBe(1);

    release.resolve();
    await expect(stopping).resolves.toEqual({ outcome: "drained" });
    expect(handlerCalls).toBe(1);
    expect(network.countKind("task.fulfill")).toBe(1);
    await expect(promiseState(network, "drain-1")).resolves.toBe("resolved");
    expect(worker.readiness()).toEqual({ state: "closed", reason: "stopped" });
  });

  it("leaves an application-owned connection open and usable after stop", async () => {
    const network = new FakeNetwork();
    const worker = await startHealthy(network);

    await worker.stop();

    expect(network.closeCalls).toBe(0);
    expect(network.closed).toBe(false);
    const received: string[] = [];
    await network.subscribe("app.events", (raw) => {
      received.push(new TextDecoder().decode(raw));
    });
    await network.publish("app.events", new TextEncoder().encode("still-open"));
    expect(received).toEqual(["still-open"]);
    await expect(network.send({ kind: "promise.get", head: HEAD, data: { id: "x" } }))
      .rejects.toMatchObject({ status: 404 });
    expect(worker.readiness()).toEqual({ state: "closed", reason: "stopped" });
  });

  it("closes an SDK-owned connection when the worker stops", async () => {
    const network = new FakeNetwork();
    const dial = vi.spyOn(NatsNetwork, "connect")
      .mockResolvedValue(network as unknown as NatsNetwork);
    const worker = await Worker.connect({ url: "nats://test", group: GROUP, pid: "pid" });
    await worker.start();
    await worker.stop();

    expect(dial).toHaveBeenCalledOnce();
    expect(network.closeCalls).toBe(1);
    expect(network.closed).toBe(true);
  });

  it("ends closed with connection_closed when an application-owned connection closes", async () => {
    const network = new FakeNetwork();
    const worker = await startHealthy(network);
    const subscriptions = network.subscriptionCount(SUBJECT);

    network.emitStatus({ type: "close" });

    expect(worker.readiness()).toEqual({ state: "closed", reason: "connection_closed" });
    await flushEventLoop();
    expect(network.subscriptionCount(SUBJECT)).toBe(subscriptions);
    await worker.stop();
    expect(worker.readiness()).toEqual({ state: "closed", reason: "connection_closed" });
  });

  it("recreates an SDK-owned connection after a terminal transport close", async () => {
    const first = new FakeNetwork();
    const second = new FakeNetwork();
    const dial = vi.spyOn(NatsNetwork, "connect")
      .mockResolvedValueOnce(first as unknown as NatsNetwork)
      .mockResolvedValueOnce(second as unknown as NatsNetwork);
    const worker = await Worker.connect({
      url: "nats://test",
      group: GROUP,
      pid: "pid",
      ttl: 1_000,
      requiredCapabilities: ["engine.info.v1"],
    });
    registerLegacy(worker);
    await worker.start();
    expect(worker.readiness()).toEqual({ state: "healthy" });

    first.emitStatus({ type: "close" });
    expect(worker.readiness()).toEqual({ state: "degraded", transport: "delivery" });

    await vi.waitFor(() => {
      expect(second.subscriptionCount(SUBJECT)).toBe(1);
      expect(worker.readiness()).toEqual({ state: "healthy" });
    }, { timeout: 4_000, interval: 25 });
    expect(dial).toHaveBeenCalledTimes(2);

    await worker.stop();
    expect(second.closeCalls).toBe(1);
  });

  it("does not reconnect an SDK-owned connection after stop", async () => {
    vi.useFakeTimers();
    const first = new FakeNetwork();
    const second = new FakeNetwork();
    const dial = vi.spyOn(NatsNetwork, "connect")
      .mockResolvedValueOnce(first as unknown as NatsNetwork)
      .mockResolvedValueOnce(second as unknown as NatsNetwork);
    const worker = await Worker.connect({
      url: "nats://test",
      group: GROUP,
      pid: "pid",
      requiredCapabilities: ["engine.info.v1"],
    });
    await worker.start();

    first.emitStatus({ type: "close" });
    await worker.stop();
    await vi.advanceTimersByTimeAsync(5_000);

    expect(dial).toHaveBeenCalledOnce();
    expect(second.subscriptionCount(SUBJECT)).toBe(0);
  });

  it("reports closed start_failed when the delivery subscription fails", async () => {
    const network = new FakeNetwork();
    vi.spyOn(network, "subscribe").mockRejectedValue(new NetworkError("subscribe failed"));
    const worker = Worker.createLocal(network, GROUP, "pid");
    registerLegacy(worker);

    await expect(worker.start()).rejects.toThrow("subscribe failed");
    expect(worker.readiness()).toEqual({ state: "closed", reason: "start_failed" });
  });

  it("reports closed engine_incompatible when required capabilities are missing", async () => {
    const network = new FakeNetwork({
      send: (env) => Promise.resolve(engineInfoResponse(env, [])),
    });
    const worker = Worker.createLocal(network, GROUP, "pid", {
      requiredCapabilities: ["engine.info.v1"],
    });

    await expect(worker.start()).rejects.toThrow("missing required capabilities");
    expect(worker.readiness()).toEqual({ state: "closed", reason: "engine_incompatible" });
  });

  it("does not send a liveness request before the first request result", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    const worker = Worker.createLocal(network, GROUP, "pid", { ttl: 1_000 });
    await worker.start();

    await vi.advanceTimersByTimeAsync(5_000);

    expect(probeCalls(network)).toBe(0);
    expect(worker.readiness()).toEqual({ state: "startup" });
    await worker.stop();
  });

  it("sends liveness no more often than the heartbeat cadence", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    const worker = await startHealthy(network);

    await vi.advanceTimersByTimeAsync(999);
    expect(probeCalls(network)).toBe(0);
    await vi.advanceTimersByTimeAsync(1);
    expect(probeCalls(network)).toBe(1);
    await vi.advanceTimersByTimeAsync(999);
    expect(probeCalls(network)).toBe(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(probeCalls(network)).toBe(2);

    await worker.stop();
  });

  it("never runs two liveness requests at once and bounds each by its timeout", async () => {
    vi.useFakeTimers();
    let active = 0;
    let maxActive = 0;
    const network = new FakeNetwork({
      send: (env, options) => {
        if (env.kind === "engine.info") return Promise.resolve(engineInfoResponse(env));
        if (env.kind !== "promise.get") return Promise.reject(statusError(404));
        active++;
        maxActive = Math.max(maxActive, active);
        return new Promise<ResponseEnvelope<unknown>>((_, reject) => {
          options?.signal?.addEventListener("abort", () => {
            active--;
            reject(new Error("aborted"));
          }, { once: true });
        }) as Promise<ResponseEnvelope<never>>;
      },
    });
    const worker = Worker.createLocal(network, GROUP, "pid", {
      ttl: 1_000,
      requiredCapabilities: ["engine.info.v1"],
    });
    await worker.start();
    expect(worker.readiness()).toEqual({ state: "healthy" });

    await vi.advanceTimersByTimeAsync(1_000);
    expect(active).toBe(1);
    await vi.advanceTimersByTimeAsync(4_999);
    expect(worker.readiness()).toEqual({ state: "healthy" });
    await vi.advanceTimersByTimeAsync(1);
    expect(worker.readiness()).toEqual({ state: "degraded", transport: "request" });

    await vi.advanceTimersByTimeAsync(10_000);
    expect(maxActive).toBe(1);

    await worker.stop();
  });

  it("stops liveness requests on stop", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    const worker = await startHealthy(network);

    await vi.advanceTimersByTimeAsync(1_000);
    expect(probeCalls(network)).toBe(1);
    await worker.stop();
    const stoppedAt = probeCalls(network);

    await vi.advanceTimersByTimeAsync(10_000);
    expect(probeCalls(network)).toBe(stoppedAt);
    expect(worker.readiness()).toEqual({ state: "closed", reason: "stopped" });
  });

  it("treats a 4xx engine reply as request transport reachable", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    const worker = await startHealthy(network);

    network.sendHandler = (env) => {
      if (env.kind === "engine.info") return Promise.resolve(engineInfoResponse(env));
      return Promise.reject(statusError(404));
    };
    await vi.advanceTimersByTimeAsync(1_000);
    expect(worker.readiness()).toEqual({ state: "healthy" });

    network.sendHandler = (env) => {
      if (env.kind === "engine.info") return Promise.resolve(engineInfoResponse(env));
      return Promise.reject(new NetworkError("transport down"));
    };
    await vi.advanceTimersByTimeAsync(1_000);
    expect(worker.readiness()).toEqual({ state: "degraded", transport: "request" });

    await worker.stop();
  });

  it.each([401, 403, 408, 429, 500, 503])(
    "treats a %i reply as request transport unavailable",
    async (status) => {
      vi.useFakeTimers();
      const network = new FakeNetwork();
      const worker = await startHealthy(network);

      network.sendHandler = (env) => {
        if (env.kind === "engine.info") return Promise.resolve(engineInfoResponse(env));
        return Promise.reject(statusError(status));
      };
      await vi.advanceTimersByTimeAsync(1_000);
      expect(worker.readiness()).toEqual({ state: "degraded", transport: "request" });

      await worker.stop();
    },
  );

  it.each([400, 404, 409, 422])(
    "treats a %i reply as request transport reachable",
    async (status) => {
      vi.useFakeTimers();
      const network = new FakeNetwork();
      const worker = await startHealthy(network);

      network.sendHandler = (env) => {
        if (env.kind === "engine.info") return Promise.resolve(engineInfoResponse(env));
        return Promise.reject(new NetworkError("transport down"));
      };
      await vi.advanceTimersByTimeAsync(1_000);
      expect(worker.readiness()).toEqual({ state: "degraded", transport: "request" });

      network.sendHandler = (env) => {
        if (env.kind === "engine.info") return Promise.resolve(engineInfoResponse(env));
        return Promise.reject(statusError(status));
      };
      await vi.advanceTimersByTimeAsync(1_000);
      expect(worker.readiness()).toEqual({ state: "healthy" });

      await worker.stop();
    },
  );
});

describe("worker readiness rules", () => {
  it("stays in startup while the first subscribe is still in flight", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    const gate = deferred<() => void>();
    const realSubscribe = network.subscribe.bind(network);
    vi.spyOn(network, "subscribe")
      .mockImplementationOnce(() => gate.promise)
      .mockImplementation(realSubscribe);
    const worker = Worker.createLocal(network, GROUP, "pid", {
      requiredCapabilities: ["engine.info.v1"],
    });
    registerLegacy(worker);

    const starting = worker.start();
    await vi.advanceTimersByTimeAsync(0);
    expect(worker.readiness()).toEqual({ state: "startup" });

    gate.resolve(() => undefined);
    await starting;
    expect(worker.readiness()).toEqual({ state: "healthy" });
    await worker.stop();
  });

  it("reports degraded(delivery) on a reconnecting status alone", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    const worker = await startHealthy(network);

    network.emitStatus({ type: "reconnecting" });

    expect(worker.readiness()).toEqual({ state: "degraded", transport: "delivery" });
    await worker.stop();
  });

  it("does not treat a stale reconnect as recovery after an SDK-owned close", async () => {
    vi.useFakeTimers();
    const first = new FakeNetwork();
    vi.spyOn(NatsNetwork, "connect").mockResolvedValue(first as unknown as NatsNetwork);
    const worker = await Worker.connect({
      url: "nats://test",
      group: GROUP,
      pid: "pid",
      ttl: 1_000,
      requiredCapabilities: ["engine.info.v1"],
    });
    await worker.start();
    expect(worker.readiness()).toEqual({ state: "healthy" });

    first.emitStatus({ type: "close" });
    expect(worker.readiness()).toEqual({ state: "degraded", transport: "delivery" });
    first.emitStatus({ type: "reconnect" });
    expect(worker.readiness()).toEqual({ state: "degraded", transport: "delivery" });

    await worker.stop();
  });

  it("ignores a close that arrives while stop is draining", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    const worker = await startHealthy(network);

    const stopping = worker.stop();
    network.emitStatus({ type: "close" });
    await stopping;

    expect(worker.readiness()).toEqual({ state: "closed", reason: "stopped" });
  });

  it("ignores a close after a failed start already closed the worker", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    vi.spyOn(network, "subscribe").mockRejectedValue(new NetworkError("subscribe failed"));
    const worker = Worker.createLocal(network, GROUP, "pid");
    registerLegacy(worker);

    await expect(worker.start()).rejects.toThrow("subscribe failed");
    expect(worker.readiness()).toEqual({ state: "closed", reason: "start_failed" });

    network.emitStatus({ type: "close" });

    expect(worker.readiness()).toEqual({ state: "closed", reason: "start_failed" });
  });

  it("does not reprocess a close once a closed reason is set", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    const worker = await startHealthy(network);
    const state = internals(worker);
    state.closedReason = "start_failed";

    network.emitStatus({ type: "close" });

    expect(worker.readiness()).toEqual({ state: "closed", reason: "start_failed" });
    await worker.stop();
  });

  it("clears the delivery flags and drops the old network on an SDK-owned close", async () => {
    vi.useFakeTimers();
    const first = new FakeNetwork();
    vi.spyOn(NatsNetwork, "connect").mockResolvedValue(first as unknown as NatsNetwork);
    const worker = await Worker.connect({ url: "nats://test", group: GROUP, pid: "pid" });
    await worker.start();

    first.emitStatus({ type: "close" });

    expect(internals(worker).deliveryConnected).toBe(false);
    expect(internals(worker).subscriptionActive).toBe(false);

    await worker.stop();
    expect(first.closeCalls).toBe(0);
  });

  it("closes an application-owned connection and stops its liveness probe", async () => {
    vi.useFakeTimers();
    let probeSignal: AbortSignal | undefined;
    const network = new FakeNetwork({
      send: (env, options) => {
        if (env.kind === "engine.info") return Promise.resolve(engineInfoResponse(env));
        if (env.kind === "promise.get") {
          probeSignal = options?.signal;
          return new Promise<ResponseEnvelope<never>>((_, reject) => {
            options?.signal?.addEventListener(
              "abort",
              () => reject(options.signal?.reason),
              { once: true },
            );
          });
        }
        return Promise.reject(statusError(404));
      },
    });
    const worker = Worker.createLocal(network, GROUP, "pid", {
      ttl: 1_000,
      requiredCapabilities: ["engine.info.v1"],
    });
    await worker.start();
    await vi.advanceTimersByTimeAsync(1_000);
    expect(probeSignal).toBeDefined();

    network.emitStatus({ type: "close" });
    await vi.advanceTimersByTimeAsync(0);

    expect(worker.readiness()).toEqual({ state: "closed", reason: "connection_closed" });
    expect(internals(worker).subscriptionActive).toBe(false);
    expect(probeSignal?.aborted).toBe(true);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("backs off SDK-owned reconnect attempts from 250ms to a 5s ceiling", async () => {
    vi.useFakeTimers();
    const first = new FakeNetwork();
    const dial = vi.spyOn(NatsNetwork, "connect")
      .mockResolvedValueOnce(first as unknown as NatsNetwork)
      .mockRejectedValue(new NetworkError("down"));
    const worker = await Worker.connect({ url: "nats://test", group: GROUP, pid: "pid" });
    await worker.start();

    first.emitStatus({ type: "close" });

    const attempts = [250, 750, 1_750, 3_750, 7_750, 12_750, 17_750];
    let previous = 0;
    for (const [index, at] of attempts.entries()) {
      await vi.advanceTimersByTimeAsync(at - previous - 1);
      expect(dial).toHaveBeenCalledTimes(index + 1);
      await vi.advanceTimersByTimeAsync(1);
      expect(dial).toHaveBeenCalledTimes(index + 2);
      previous = at;
    }

    await worker.stop();
  });

  it("schedules the next owned reconnect after a failed attempt", async () => {
    vi.useFakeTimers();
    const first = new FakeNetwork();
    const second = new FakeNetwork();
    const dial = vi.spyOn(NatsNetwork, "connect")
      .mockResolvedValueOnce(first as unknown as NatsNetwork)
      .mockRejectedValueOnce(new NetworkError("down"))
      .mockResolvedValueOnce(second as unknown as NatsNetwork);
    const worker = await Worker.connect({ url: "nats://test", group: GROUP, pid: "pid" });
    registerLegacy(worker);
    await worker.start();

    first.emitStatus({ type: "close" });
    await vi.advanceTimersByTimeAsync(250);
    expect(dial).toHaveBeenCalledTimes(2);
    await vi.advanceTimersByTimeAsync(500);
    expect(dial).toHaveBeenCalledTimes(3);
    expect(second.subscriptionCount(SUBJECT)).toBe(1);

    await worker.stop();
  });

  it("resets the reconnect attempt counter after a successful reconnect", async () => {
    vi.useFakeTimers();
    const first = new FakeNetwork();
    const second = new FakeNetwork();
    const third = new FakeNetwork();
    const dial = vi.spyOn(NatsNetwork, "connect")
      .mockResolvedValueOnce(first as unknown as NatsNetwork)
      .mockResolvedValueOnce(second as unknown as NatsNetwork)
      .mockResolvedValueOnce(third as unknown as NatsNetwork);
    const worker = await Worker.connect({
      url: "nats://test",
      group: GROUP,
      pid: "pid",
      ttl: 1_000,
      requiredCapabilities: ["engine.info.v1"],
    });
    registerLegacy(worker);
    await worker.start();

    first.emitStatus({ type: "close" });
    await vi.advanceTimersByTimeAsync(250);
    expect(second.subscriptionCount(SUBJECT)).toBe(1);
    expect(worker.readiness()).toEqual({ state: "healthy" });

    second.emitStatus({ type: "close" });
    await vi.advanceTimersByTimeAsync(249);
    expect(dial).toHaveBeenCalledTimes(2);
    await vi.advanceTimersByTimeAsync(1);
    expect(dial).toHaveBeenCalledTimes(3);

    await worker.stop();
  });

  it("resets the reconnect attempt counter after a reconnect status", async () => {
    vi.useFakeTimers();
    const first = new FakeNetwork();
    const dial = vi.spyOn(NatsNetwork, "connect")
      .mockResolvedValueOnce(first as unknown as NatsNetwork)
      .mockRejectedValue(new NetworkError("down"));
    const worker = await Worker.connect({ url: "nats://test", group: GROUP, pid: "pid" });
    await worker.start();

    first.emitStatus({ type: "close" });
    await vi.advanceTimersByTimeAsync(250);
    expect(dial).toHaveBeenCalledTimes(2);

    first.emitStatus({ type: "reconnect" });
    await vi.advanceTimersByTimeAsync(500);
    expect(dial).toHaveBeenCalledTimes(3);

    await vi.advanceTimersByTimeAsync(249);
    expect(dial).toHaveBeenCalledTimes(3);
    await vi.advanceTimersByTimeAsync(1);
    expect(dial).toHaveBeenCalledTimes(4);

    await worker.stop();
  });

  it("keeps one reconnect timer when close arrives twice", async () => {
    vi.useFakeTimers();
    const first = new FakeNetwork();
    const dial = vi.spyOn(NatsNetwork, "connect")
      .mockResolvedValue(first as unknown as NatsNetwork);
    const worker = await Worker.connect({ url: "nats://test", group: GROUP, pid: "pid" });
    await worker.start();

    first.emitStatus({ type: "close" });
    first.emitStatus({ type: "close" });

    expect(vi.getTimerCount()).toBe(1);
    await vi.advanceTimersByTimeAsync(250);
    expect(dial).toHaveBeenCalledTimes(2);
    await worker.stop();
  });

  it("clears a pending reconnect timer on stop", async () => {
    vi.useFakeTimers();
    const first = new FakeNetwork();
    vi.spyOn(NatsNetwork, "connect").mockResolvedValue(first as unknown as NatsNetwork);
    const worker = await Worker.connect({ url: "nats://test", group: GROUP, pid: "pid" });
    await worker.start();

    first.emitStatus({ type: "close" });
    expect(vi.getTimerCount()).toBe(1);

    await worker.stop();

    expect(vi.getTimerCount()).toBe(0);
  });

  it("does not subscribe when stop lands while a reconnect connect is in flight", async () => {
    vi.useFakeTimers();
    const first = new FakeNetwork();
    const second = new FakeNetwork();
    const connect = deferred<NatsNetwork>();
    vi.spyOn(NatsNetwork, "connect")
      .mockResolvedValueOnce(first as unknown as NatsNetwork)
      .mockImplementationOnce(() => connect.promise);
    const secondSubscribe = vi.spyOn(second, "subscribe");
    const worker = await Worker.connect({ url: "nats://test", group: GROUP, pid: "pid" });
    await worker.start();

    first.emitStatus({ type: "close" });
    await vi.advanceTimersByTimeAsync(250);
    const stopping = worker.stop();
    await stopping;

    connect.resolve(second as unknown as NatsNetwork);
    await vi.advanceTimersByTimeAsync(0);

    expect(secondSubscribe).not.toHaveBeenCalled();
    expect(second.closeCalls).toBe(0);
  });

  it("skips a liveness probe while a normal request result is newer than the cadence", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork({
      send: (env) => {
        if (env.kind === "engine.info") return Promise.resolve(engineInfoResponse(env));
        return Promise.reject(statusError(404));
      },
    });
    const worker = Worker.createLocal(network, GROUP, "pid", {
      ttl: 1_000,
      requiredCapabilities: ["engine.info.v1"],
    });
    registerLegacy(worker);
    await worker.start();
    expect(worker.readiness()).toEqual({ state: "healthy" });

    await vi.advanceTimersByTimeAsync(400);
    await network.publish(SUBJECT, executeMessage("fresh-result", 1));
    await vi.advanceTimersByTimeAsync(0);
    expect(network.countKind("task.acquire")).toBe(1);

    await vi.advanceTimersByTimeAsync(600);
    expect(probeCalls(network)).toBe(0);
    await vi.advanceTimersByTimeAsync(1_000);
    expect(probeCalls(network)).toBe(1);

    await worker.stop();
  });

  it("uses half the lease as the liveness cadence", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    const worker = Worker.createLocal(network, GROUP, "pid", {
      ttl: 3_000,
      requiredCapabilities: ["engine.info.v1"],
    });
    await worker.start();

    await vi.advanceTimersByTimeAsync(1_499);
    expect(probeCalls(network)).toBe(0);
    await vi.advanceTimersByTimeAsync(1);
    expect(probeCalls(network)).toBe(1);

    await worker.stop();
  });

  it("keeps one liveness interval however many request results arrive", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    const worker = Worker.createLocal(network, GROUP, "pid", {
      ttl: 1_000,
      requiredCapabilities: ["engine.info.v1"],
    });
    await worker.start();
    expect(vi.getTimerCount()).toBe(1);

    for (const id of ["one", "two", "three"]) {
      await network.publish(SUBJECT, executeMessage(id, 1));
      await vi.advanceTimersByTimeAsync(0);
    }

    expect(vi.getTimerCount()).toBe(1);
    await vi.advanceTimersByTimeAsync(1_000);
    expect(probeCalls(network)).toBe(1);

    await worker.stop();
  });

  it("clears the liveness interval and subscription flag on stop", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    const worker = await startHealthy(network);
    expect(vi.getTimerCount()).toBe(1);

    await worker.stop();

    expect(vi.getTimerCount()).toBe(0);
    expect(internals(worker).subscriptionActive).toBe(false);
  });

  it("aborts an in-flight liveness probe on stop", async () => {
    vi.useFakeTimers();
    let probeSignal: AbortSignal | undefined;
    const network = new FakeNetwork({
      send: (env, options) => {
        if (env.kind === "engine.info") return Promise.resolve(engineInfoResponse(env));
        if (env.kind === "promise.get") {
          probeSignal = options?.signal;
          return new Promise<ResponseEnvelope<never>>((_, reject) => {
            options?.signal?.addEventListener(
              "abort",
              () => reject(options.signal?.reason),
              { once: true },
            );
          });
        }
        return Promise.reject(statusError(404));
      },
    });
    const worker = Worker.createLocal(network, GROUP, "pid", {
      ttl: 1_000,
      requiredCapabilities: ["engine.info.v1"],
    });
    await worker.start();
    await vi.advanceTimersByTimeAsync(1_000);
    expect(probeSignal).toBeDefined();

    await worker.stop();

    expect(probeSignal?.aborted).toBe(true);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("does not restart the liveness interval for a result that arrives after stop", async () => {
    vi.useFakeTimers();
    const acquire = pendingRejection();
    const network = new FakeNetwork({
      send: (env) => {
        if (env.kind === "engine.info") return Promise.resolve(engineInfoResponse(env));
        if (env.kind === "task.acquire") {
          return acquire.promise as Promise<ResponseEnvelope<never>>;
        }
        return Promise.reject(statusError(404));
      },
    });
    const worker = Worker.createLocal(network, GROUP, "pid", {
      ttl: 1_000,
      requiredCapabilities: ["engine.info.v1"],
    });
    registerLegacy(worker);
    await worker.start();
    await network.publish(SUBJECT, executeMessage("late", 1));
    await vi.advanceTimersByTimeAsync(0);

    const stopping = worker.stop();
    await vi.advanceTimersByTimeAsync(0);
    acquire.reject(statusError(404));
    await stopping;

    expect(vi.getTimerCount()).toBe(0);
  });

  it("does not probe on a tick after the worker is closed", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    const worker = Worker.createLocal(network, GROUP, "pid", {
      ttl: 1_000,
      requiredCapabilities: ["engine.info.v1"],
    });
    registerLegacy(worker);
    await worker.start();
    const realSubscribe = network.subscribe.bind(network);
    vi.spyOn(network, "subscribe")
      .mockImplementationOnce(() => Promise.reject(new NetworkError("no subscribe")))
      .mockImplementation(realSubscribe);

    await expect(worker.start()).rejects.toThrow("no subscribe");
    expect(worker.readiness()).toEqual({ state: "closed", reason: "start_failed" });
    expect(vi.getTimerCount()).toBe(1);
    const before = probeCalls(network);

    await vi.advanceTimersByTimeAsync(1_000);

    expect(probeCalls(network)).toBe(before);
  });

  it("does not invoke a probe on a tick before the first request result", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    const worker = Worker.createLocal(network, GROUP, "pid", { ttl: 1_000 });
    await worker.start();
    const state = internals(worker);
    state.lastRequestResultAt = 0;
    const runProbe = vi.spyOn(state, "runProbe").mockResolvedValue(undefined);

    state.onProbeTick();

    expect(runProbe).not.toHaveBeenCalled();
    await worker.stop();
  });

  it("does not invoke a probe on a tick while one is in flight", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    const worker = await startHealthy(network);
    const state = internals(worker);
    state.probeInFlight = true;
    state.lastRequestResultAt = 0;
    const runProbe = vi.spyOn(state, "runProbe").mockResolvedValue(undefined);

    state.onProbeTick();

    expect(runProbe).not.toHaveBeenCalled();
    await worker.stop();
  });

  it("does not invoke a probe on a tick while stop or close is set", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    const worker = await startHealthy(network);
    const state = internals(worker);
    state.stopRequested = true;
    state.lastRequestResultAt = 0;
    const runProbe = vi.spyOn(state, "runProbe").mockResolvedValue(undefined);

    state.onProbeTick();

    expect(runProbe).not.toHaveBeenCalled();
    await worker.stop();
  });

  it("does not let a probe result alone leave startup", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    const worker = Worker.createLocal(network, GROUP, "pid", { ttl: 1_000 });
    await worker.start();
    expect(worker.readiness()).toEqual({ state: "startup" });

    await internals(worker).runProbe();

    expect(worker.readiness()).toEqual({ state: "startup" });
    await worker.stop();
  });

  it("does not run a second probe while one is in flight", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    const worker = await startHealthy(network);
    const state = internals(worker);
    state.probeInFlight = true;
    const before = probeCalls(network);

    await state.runProbe();

    expect(probeCalls(network)).toBe(before);
    await worker.stop();
  });

  it("does not run a probe after stop", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    const worker = await startHealthy(network);
    await worker.stop();
    const before = probeCalls(network);

    await internals(worker).runProbe();

    expect(probeCalls(network)).toBe(before);
  });

  it("does not record a probe that ends after the worker is closed", async () => {
    vi.useFakeTimers();
    const gate = pendingRejection();
    const network = new FakeNetwork({
      send: (env) => {
        if (env.kind === "engine.info") return Promise.resolve(engineInfoResponse(env));
        if (env.kind === "promise.get") {
          return gate.promise as Promise<ResponseEnvelope<never>>;
        }
        return Promise.reject(statusError(404));
      },
    });
    const worker = Worker.createLocal(network, GROUP, "pid", {
      ttl: 1_000,
      requiredCapabilities: ["engine.info.v1"],
    });
    await worker.start();
    const state = internals(worker);
    const probe = state.runProbe();
    await vi.advanceTimersByTimeAsync(0);
    expect(state.requestAvailable).toBe(true);

    state.closedReason = "start_failed";
    gate.reject(new NetworkError("late"));
    await probe;

    expect(state.requestAvailable).toBe(true);
    await worker.stop();
  });

  it("ignores a probe that completes after stop and restart", async () => {
    vi.useFakeTimers();
    const pending: Array<{ reject: (error: unknown) => void }> = [];
    const network = new FakeNetwork({
      send: (env) => {
        if (env.kind === "engine.info") return Promise.resolve(engineInfoResponse(env));
        if (env.kind === "promise.get") {
          return new Promise<ResponseEnvelope<never>>((_, reject) => {
            pending.push({ reject });
          });
        }
        return Promise.reject(statusError(404));
      },
    });
    const worker = Worker.createLocal(network, GROUP, "pid", {
      ttl: 1_000,
      requiredCapabilities: ["engine.info.v1"],
    });
    await worker.start();
    await vi.advanceTimersByTimeAsync(1_000);
    expect(pending).toHaveLength(1);

    await worker.stop();
    await worker.start();
    expect(worker.readiness()).toEqual({ state: "healthy" });

    pending[0]!.reject(new NetworkError("stale probe"));
    await vi.advanceTimersByTimeAsync(0);

    expect(worker.readiness()).toEqual({ state: "healthy" });
    await worker.stop();
  });

  it("does not schedule a reconnect from the internal scheduler after stop", async () => {
    vi.useFakeTimers();
    const first = new FakeNetwork();
    vi.spyOn(NatsNetwork, "connect").mockResolvedValue(first as unknown as NatsNetwork);
    const worker = await Worker.connect({ url: "nats://test", group: GROUP, pid: "pid" });
    await worker.start();
    await worker.stop();
    expect(vi.getTimerCount()).toBe(0);

    internals(worker).scheduleOwnedReconnect();

    expect(vi.getTimerCount()).toBe(0);
  });

  it("does not reconnect from the internal reconnect path after stop", async () => {
    vi.useFakeTimers();
    const first = new FakeNetwork();
    const dial = vi.spyOn(NatsNetwork, "connect")
      .mockResolvedValue(first as unknown as NatsNetwork);
    const worker = await Worker.connect({ url: "nats://test", group: GROUP, pid: "pid" });
    await worker.start();
    await worker.stop();
    expect(dial).toHaveBeenCalledTimes(1);

    await internals(worker).reconnectOwned();

    expect(dial).toHaveBeenCalledTimes(1);
  });

  it("does not let a superseded start failure set the closed reason", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    const realSubscribe = network.subscribe.bind(network);
    let rejectFirst!: (error: unknown) => void;
    vi.spyOn(network, "subscribe")
      .mockImplementationOnce(() => new Promise<() => void>((_, reject) => {
        rejectFirst = reject;
      }))
      .mockImplementation(realSubscribe);
    const worker = Worker.createLocal(network, GROUP, "pid", {
      requiredCapabilities: ["engine.info.v1"],
    });
    registerLegacy(worker);

    const firstStart = worker.start();
    await vi.advanceTimersByTimeAsync(0);
    const secondStart = worker.start();
    await secondStart;
    expect(worker.readiness()).toEqual({ state: "healthy" });

    rejectFirst(new NetworkError("superseded"));
    await expect(firstStart).rejects.toThrow("superseded");

    expect(worker.readiness()).toEqual({ state: "healthy" });
    await worker.stop();
  });

  it("does not set a closed reason when the caller aborts start", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    const realSubscribe = network.subscribe.bind(network);
    let rejectSubscribe!: (error: unknown) => void;
    vi.spyOn(network, "subscribe")
      .mockImplementationOnce(() => new Promise<() => void>((_, reject) => {
        rejectSubscribe = reject;
      }))
      .mockImplementation(realSubscribe);
    const worker = Worker.createLocal(network, GROUP, "pid");
    registerLegacy(worker);
    const controller = new AbortController();

    const starting = worker.start({ signal: controller.signal });
    await vi.advanceTimersByTimeAsync(0);
    controller.abort();
    rejectSubscribe(new NetworkError("late failure"));
    await expect(starting).rejects.toThrow("late failure");

    expect(worker.readiness()).toEqual({ state: "startup" });
  });

  it("does not set a closed reason when start fails with an abort error", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    vi.spyOn(network, "subscribe").mockRejectedValue(
      Object.assign(new Error("cancelled"), { name: "AbortError" }),
    );
    const worker = Worker.createLocal(network, GROUP, "pid");
    registerLegacy(worker);

    await expect(worker.start()).rejects.toThrow("cancelled");

    expect(worker.readiness()).toEqual({ state: "startup" });
  });

  it("clears a previous closed reason when the worker is started again", async () => {
    vi.useFakeTimers();
    const network = new FakeNetwork();
    const worker = await startHealthy(network);
    network.emitStatus({ type: "close" });
    expect(worker.readiness()).toEqual({ state: "closed", reason: "connection_closed" });

    const realSubscribe = network.subscribe.bind(network);
    const gate = deferred<() => void>();
    vi.spyOn(network, "subscribe")
      .mockImplementationOnce(() => gate.promise)
      .mockImplementation(realSubscribe);

    const restarting = worker.start();
    await vi.advanceTimersByTimeAsync(0);
    expect(worker.readiness()).toEqual({ state: "startup" });

    gate.resolve(() => undefined);
    await restarting;
    expect(worker.readiness()).toEqual({ state: "healthy" });
    await worker.stop();
  });

  it("does not record a request aborted by the caller as a request result", async () => {
    vi.useFakeTimers();
    let discoveryStarted = false;
    const network = new FakeNetwork({
      send: (env, options) => {
        if (env.kind === "engine.info") {
          discoveryStarted = true;
          return new Promise<ResponseEnvelope<never>>((_, reject) => {
            const signal = options?.signal;
            if (signal?.aborted) {
              reject(signal.reason);
              return;
            }
            signal?.addEventListener("abort", () => reject(signal.reason), { once: true });
          });
        }
        return Promise.reject(statusError(404));
      },
    });
    const worker = Worker.createLocal(network, GROUP, "pid", {
      ttl: 1_000,
      requiredCapabilities: ["engine.info.v1"],
    });
    const controller = new AbortController();

    const starting = worker.start({ signal: controller.signal });
    await vi.advanceTimersByTimeAsync(0);
    expect(discoveryStarted).toBe(true);
    controller.abort();
    await expect(starting).rejects.toBeTruthy();
    expect(probeCalls(network)).toBe(0);

    await vi.advanceTimersByTimeAsync(5_000);

    expect(probeCalls(network)).toBe(0);
  });

  it.each([0, 100, 199])(
    "treats a status %i reply as request transport unavailable",
    async (status) => {
      vi.useFakeTimers();
      const network = new FakeNetwork();
      const worker = await startHealthy(network);

      network.sendHandler = (env) => {
        if (env.kind === "engine.info") return Promise.resolve(engineInfoResponse(env));
        return Promise.reject(statusError(status));
      };
      await vi.advanceTimersByTimeAsync(1_000);

      expect(worker.readiness()).toEqual({ state: "degraded", transport: "request" });
      await worker.stop();
    },
  );
});
