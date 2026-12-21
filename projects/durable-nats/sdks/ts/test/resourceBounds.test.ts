import { afterEach, describe, expect, it, vi } from "vitest";
import {
  Client,
  ConnectNetwork,
  Handle,
  LocalNetwork,
  NatsNetwork,
  NetworkError,
  PromiseNamespace,
  Worker,
  defaultCodec,
  workerSubject,
  type NetworkStatus,
} from "../src/index.js";
import type { ClientResourceCounts } from "../src/client.js";
import type { LocalNetworkResourceCounts } from "../src/network.js";
import { NoOpTraceCollector } from "../src/trace.js";
import type { Network } from "../src/network.js";
import type { RequestEnvelope, ResponseEnvelope, TaskCreateResponse } from "../src/wire.js";
import { loadResourceBoundsFixture } from "./helpers/resourceBoundsFixture.ts";

const MEASURE = process.env["DURABLE_RESOURCE_BOUNDS_MEASURE"] === "1";

function measured(label: string, value: unknown): void {
  if (MEASURE) console.error(`MEASURED ${label} ${JSON.stringify(value)}`);
}

const HEAD = { corrId: "", version: "" };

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

class SuspensionTrace extends NoOpTraceCollector {
  private readonly waiting = new Map<string, () => void>();
  private readonly suspended = new Set<string>();

  override suspend(id: string): void {
    this.suspended.add(id);
    const wake = this.waiting.get(id);
    if (wake) {
      this.waiting.delete(id);
      wake();
    }
  }

  async wait(id: string): Promise<void> {
    if (this.suspended.delete(id)) return;
    await new Promise<void>((resolve) => this.waiting.set(id, resolve));
  }
}

interface SdkCounts {
  activeLocalRuns: number;
  resultWaits: number;
  resultWaitTimers: number;
  pollTimers: number;
  inspectTimers: number;
  listenerSubscriptions: number;
  listenerAddresses: number;
  listenerRegistrations: number;
  callbackAddresses: number;
  callbackRegistrations: number;
  subscriptionSubjects: number;
  subscriptions: number;
}

function sdkCounts(client: Client): SdkCounts {
  const counts = client.resourceCountsForTest();
  const network = counts.network;
  if (network === undefined || !("listenerAddresses" in network)) {
    throw new Error("local client must expose local network counts");
  }
  return {
    activeLocalRuns: counts.activeLocalRuns,
    resultWaits: counts.waits.activeResultWaits,
    resultWaitTimers: counts.waits.resultWaitTimers,
    pollTimers: counts.waits.pollTimers,
    inspectTimers: counts.waits.inspectTimers,
    listenerSubscriptions: counts.waits.listenerSubscriptions,
    listenerAddresses: network.listenerAddresses,
    listenerRegistrations: network.listenerRegistrations,
    callbackAddresses: network.callbackAddresses,
    callbackRegistrations: network.callbackRegistrations,
    subscriptionSubjects: network.subscriptionSubjects,
    subscriptions: network.subscriptions,
  };
}

function backendCounts(client: Client): Pick<
  LocalNetworkResourceCounts,
  "promises" | "tasks" | "schedules" | "retainedPromisePayloads"
> {
  const network = client.resourceCountsForTest().network;
  if (network === undefined || !("promises" in network)) {
    throw new Error("local client must expose local network counts");
  }
  return {
    promises: network.promises,
    tasks: network.tasks,
    schedules: network.schedules,
    retainedPromisePayloads: network.retainedPromisePayloads,
  };
}

async function runSuspendResumeCycles(
  client: Client,
  trace: SuspensionTrace,
  prefix: string,
  cycles: number,
): Promise<void> {
  for (let index = 0; index < cycles; index++) {
    const id = `${prefix}-${index}`;
    const childId = `${id}.0`;
    const handle = await client.workflows.start(id, "parent", [index]);
    const waiting = handle.result({ timeoutMs: 5_000 });
    await trace.wait(id);
    await client.promises.resolve(childId, index * 2);
    await client.workflows.start(id, "parent", [index]);
    await expect(waiting).resolves.toBe(index * 2);
  }
}

class StatusNetwork extends LocalNetwork {
  private readonly statusListeners = new Set<(status: NetworkStatus) => void>();

  onStatus(listener: (status: NetworkStatus) => void): () => void {
    this.statusListeners.add(listener);
    return () => this.statusListeners.delete(listener);
  }

  statusListenerCountForTest(): number {
    return this.statusListeners.size;
  }
}

class OutageStatusNetwork extends StatusNetwork {
  failRequests = false;

  override async send<D, R>(
    env: RequestEnvelope<D>,
  ): Promise<ResponseEnvelope<R>> {
    if (this.failRequests) throw new NetworkError("request path down");
    return super.send<D, R>(env);
  }
}

async function createTask(
  network: Network,
  id: string,
  functionName: string,
  group: string,
): Promise<number> {
  const response = await network.send<unknown, TaskCreateResponse>({
    kind: "task.create",
    head: HEAD,
    data: {
      pid: "creator",
      ttl: 30_000,
      action: {
        kind: "promise.create",
        head: HEAD,
        data: {
          id,
          timeoutAt: Date.now() + 60_000,
          param: defaultCodec.encode([]),
          tags: {
            "workflow:fn": functionName,
            "workflow:target": workerSubject(group),
          },
        },
      },
    },
  });
  await network.send({
    kind: "task.release",
    head: HEAD,
    data: { id, version: response.data.task.version },
  });
  return response.data.task.version;
}

async function settlePromise(network: Network, id: string, value: unknown): Promise<void> {
  await network.send({
    kind: "promise.settle",
    head: HEAD,
    data: { id, state: "resolved", value: defaultCodec.encode(value) },
  });
}

async function createPendingPromise(network: LocalNetwork, id: string): Promise<void> {
  await network.send({
    kind: "promise.create",
    head: HEAD,
    data: {
      id,
      timeoutAt: Number.MAX_SAFE_INTEGER,
      param: defaultCodec.encode([]),
      tags: { "workflow:external": "true" },
    },
  });
}

afterEach(() => {
  vi.useRealTimers();
});

describe("resource bounds", () => {
  it("fixed suspend and resume workload reaches a per-process plateau", async () => {
    const fixture = loadResourceBoundsFixture();
    const trace = new SuspensionTrace();
    const client = Client.local({ group: "resource-cycles", trace });
    client.register("child", async (_ctx, value: unknown) => value);
    client.register("parent", function* (ctx: any, value: unknown) {
      const child = yield* ctx.rpc("child", value);
      return child;
    });

    try {
      await runSuspendResumeCycles(
        client,
        trace,
        "cycle-n",
        fixture.workload.offlineCyclesN,
      );
      const atN = { sdk: sdkCounts(client), backend: backendCounts(client) };
      await runSuspendResumeCycles(
        client,
        trace,
        "cycle-2n",
        fixture.workload.offlineCycles2N - fixture.workload.offlineCyclesN,
      );
      const at2N = { sdk: sdkCounts(client), backend: backendCounts(client) };

      measured("suspend_resume", { atN, at2N });
      expect(atN.sdk).toEqual(fixture.offline.suspendResumeSdk);
      expect(at2N.sdk).toEqual(atN.sdk);
      expect(atN.backend).toEqual(fixture.offline.suspendResumeBackendAtN);
      expect(at2N.backend).toEqual(fixture.offline.suspendResumeBackendAt2N);
      const cycleCount =
        fixture.workload.offlineCycles2N - fixture.workload.offlineCyclesN;
      expect({
        promises: at2N.backend.promises - atN.backend.promises,
        tasks: at2N.backend.tasks - atN.backend.tasks,
        schedules: at2N.backend.schedules - atN.backend.schedules,
        retainedPromisePayloads:
          at2N.backend.retainedPromisePayloads - atN.backend.retainedPromisePayloads,
      }).toEqual({
        promises: fixture.offline.suspendResumeBackendPerCycle.promises * cycleCount,
        tasks: fixture.offline.suspendResumeBackendPerCycle.tasks * cycleCount,
        schedules: fixture.offline.suspendResumeBackendPerCycle.schedules * cycleCount,
        retainedPromisePayloads:
          fixture.offline.suspendResumeBackendPerCycle.retainedPromisePayloads * cycleCount,
      });
    } finally {
      await client.close();
    }
  });

  it("abandoned result waits release caller resources and listener addresses at settlement", async () => {
    vi.useFakeTimers();
    const fixture = loadResourceBoundsFixture();
    const network = new LocalNetwork();
    const promises = new PromiseNamespace(network, defaultCodec);

    async function abandon(count: number, prefix: string): Promise<void> {
      for (let index = 0; index < count; index++) {
        const id = `${prefix}-${index}`;
        await createPendingPromise(network, id);
        const handle = new Handle(id, promises, defaultCodec, network);
        if (index % 2 === 0) {
          const waiting = handle.result({ timeoutMs: 10 }).catch(() => undefined);
          await vi.advanceTimersByTimeAsync(10);
          await waiting;
        } else {
          const controller = new AbortController();
          const waiting = handle.result({ signal: controller.signal }).catch(() => undefined);
          await vi.advanceTimersByTimeAsync(1);
          controller.abort();
          await vi.advanceTimersByTimeAsync(0);
          await waiting;
        }
        expect(promises.resourceCountsForTest()).toEqual({
          activeResultWaits: 0,
          resultWaitTimers: 0,
          pollTimers: 0,
          inspectTimers: 0,
          listenerSubscriptions: 0,
        });
      }
    }

    await abandon(fixture.workload.abandonedN, "wait-n");
    const atN = network.resourceCountsForTest();
    await abandon(
      fixture.workload.abandoned2N - fixture.workload.abandonedN,
      "wait-2n",
    );
    const at2N = network.resourceCountsForTest();
    measured("abandoned_wait", { atN, at2N });

    expect(atN).toEqual(fixture.offline.abandonedAtN);
    expect(at2N).toEqual(fixture.offline.abandonedAt2N);

    const abandonedN = fixture.workload.abandonedN;
    for (let index = 0; index < fixture.workload.abandoned2N; index++) {
      const prefix = index < abandonedN ? "wait-n" : "wait-2n";
      const id = `${prefix}-${index % abandonedN}`;
      await settlePromise(network, id, "done");
    }
    const settled = network.resourceCountsForTest();
    measured("abandoned_wait_settled", settled);
    expect(settled).toEqual(fixture.offline.abandonedAfterSettlement);
    expect(promises.resourceCountsForTest()).toEqual(fixture.offline.callerAfterWait);
  });

  it("worker stop releases in-flight and half-processed deliveries", async () => {
    const network = new StatusNetwork();
    const group = "resource-stop";
    const worker = Worker.createLocal(network, group, "worker-a", { maxConcurrency: 1 });
    const entered = deferred();
    const release = deferred();

    worker.register("slow", async () => {
      entered.resolve();
      await release.promise;
      return "done";
    });
    const firstVersion = await createTask(network, "stop-active", "slow", group);
    const secondVersion = await createTask(network, "stop-queued", "slow", group);
    await worker.start();
    network.publish(workerSubject(group), executeMessage("stop-active", firstVersion));
    await entered.promise;
    network.publish(workerSubject(group), executeMessage("stop-queued", secondVersion));
    await vi.waitFor(() => {
      expect(worker.resourceCountsForTest().admissionWaiters).toBe(1);
    });

    const before = worker.resourceCountsForTest();
    const stopping = worker.stop();
    release.resolve();
    await stopping;
    const after = worker.resourceCountsForTest();
    measured("worker_stop", {
      before,
      after,
      statusListeners: network.statusListenerCountForTest(),
    });

    const fixture = loadResourceBoundsFixture();
    expect(after).toEqual(fixture.offline.workerAfterStop);
    expect(network.statusListenerCountForTest()).toBe(
      fixture.offline.workerStatusListenersAfterStop,
    );
    expect(network.resourceCountsForTest().subscriptions).toBe(
      fixture.offline.workerSubscriptionsAfterStop,
    );

    const replacementVersion = await createTask(
      network,
      "stop-replacement",
      "slow",
      group,
    );
    const replacement = Worker.createLocal(network, group, "worker-b");
    replacement.register("slow", async () => "replacement");
    await replacement.start();
    expect(network.statusListenerCountForTest()).toBe(1);
    expect(network.resourceCountsForTest().subscriptions).toBe(1);
    network.publish(
      workerSubject(group),
      executeMessage("stop-replacement", replacementVersion),
    );
    await vi.waitFor(async () => {
      const response = await network.send<{ id: string }, { promise: { state: string } }>({
        kind: "promise.get",
        head: HEAD,
        data: { id: "stop-replacement" },
      });
      expect(response.data.promise.state).toBe("resolved");
    });
    await replacement.stop();
    expect(network.statusListenerCountForTest()).toBe(0);
    expect(network.resourceCountsForTest().subscriptions).toBe(0);
  });

  it("worker stop keeps retry telemetry readable while releasing delivery resources", async () => {
    const network = new StatusNetwork();
    const group = "resource-retry-stop";
    const version = await createTask(network, "retry-stop", "fails", group);
    const worker = Worker.createLocal(network, group, "worker-retry");
    worker.register("fails", async () => {
      throw new Error("retry");
    }, { retry: { policyId: "resource-retry-stop", nextDelayMs: (attempt: number) => (attempt === 0 ? 0 : 50) } });
    await worker.start();
    network.publish(workerSubject(group), executeMessage("retry-stop", version));
    await vi.waitFor(() => {
      expect(worker.retryAttempt("retry-stop")).toBe(1);
    });

    await worker.stop();
    const after = worker.resourceCountsForTest();
    measured("retry_stop", after);
    expect(after).toEqual(loadResourceBoundsFixture().offline.retryAfterStop);
    expect(after.attemptCounts).toBe(1);
  });

  it("worker stop drops outage bookkeeping", async () => {
    const network = new OutageStatusNetwork();
    const group = "resource-outage-stop";
    const version = await createTask(network, "outage-stop", "work", group);
    const worker = Worker.createLocal(network, group, "worker-outage", { ttl: 1_000 });
    worker.register("work", async () => "done");
    await worker.start();
    network.publish(workerSubject(group), executeMessage("outage-stop", version));
    await vi.waitFor(async () => {
      const response = await network.send<{ id: string }, { promise: { state: string } }>({
        kind: "promise.get",
        head: HEAD,
        data: { id: "outage-stop" },
      });
      expect(response.data.promise.state).toBe("resolved");
    });

    network.failRequests = true;
    await vi.waitFor(() => {
      expect(worker.resourceCountsForTest().requestOutageFailures).toBeGreaterThan(0);
    }, { timeout: 5_000, interval: 25 });
    const deliveryState = worker as unknown as {
      noteDeliveryFailure(operation: string, error: unknown): void;
      blockedDeliveries: Map<string, Error>;
    };
    deliveryState.noteDeliveryFailure("subscribe", new NetworkError("delivery down"));
    deliveryState.blockedDeliveries.set("stale-delivery", new Error("stale"));
    expect(worker.resourceCountsForTest().deliveryOutageFailures).toBe(1);
    expect(worker.resourceCountsForTest().blockedDeliveries).toBe(1);
    await worker.stop();
    const after = worker.resourceCountsForTest();
    measured("outage_stop", after);
    expect(after).toEqual(loadResourceBoundsFixture().offline.outageAfterStop);
    expect(after.deliveryOutageFailures).toBe(0);
  });

  it("bounds retry telemetry by concurrent admissions", async () => {
    const network = new StatusNetwork();
    const group = "resource-retry-bound";
    const ids = ["retry-bound-1", "retry-bound-2", "retry-bound-3"];
    const versions: number[] = [];
    for (const id of ids) {
      versions.push(await createTask(network, id, "fails", group));
    }
    const worker = Worker.createLocal(network, group, "worker-bound", {
      maxConcurrency: 2,
    });
    worker.register("fails", async () => {
      throw new Error("retry");
    }, { retry: { policyId: "resource-retry-bound", nextDelayMs: (attempt: number) => (attempt === 0 ? 0 : 250) } });
    await worker.start();
    for (const [index, id] of ids.entries()) {
      network.publish(
        workerSubject(group),
        executeMessage(id, versions[index]!),
      );
    }
    await vi.waitFor(() => {
      expect(worker.resourceCountsForTest().attemptCounts).toBe(2);
      expect(worker.resourceCountsForTest().admissionWaiters).toBe(1);
    }, { timeout: 2_000, interval: 5 });

    await worker.stop();
    const after = worker.resourceCountsForTest();
    measured("retry_bound", after);
    expect(after.attemptCounts).toBe(2);
    expect(after.admissionWaiters).toBe(0);
    expect(after.activeDeliveries).toBe(0);

    const replacement = Worker.createLocal(network, group, "worker-bound-2");
    expect(replacement.retryAttempt(ids[0]!)).toBe(0);
    await replacement.stop();
  });

  it("closing a client or network releases what it still retains", async () => {
    const network = new LocalNetwork();
    await createPendingPromise(network, "close-wait");
    const closePromises = new PromiseNamespace(network, defaultCodec);
    const inspectHandle = new Handle("close-wait", closePromises, defaultCodec, network);
    await inspectHandle.inspect();
    expect(closePromises.resourceCountsForTest().inspectTimers).toBe(0);
    await network.send({
      kind: "promise.create",
      head: HEAD,
      data: {
        id: "close-awaiter",
        timeoutAt: Number.MAX_SAFE_INTEGER,
        param: defaultCodec.encode([]),
        tags: { "workflow:target": "workers.close" },
      },
    });
    await network.send({
      kind: "promise.register_listener",
      head: HEAD,
      data: { awaited: "close-wait", address: "close-inbox" },
    });
    await network.send({
      kind: "promise.register_callback",
      head: HEAD,
      data: { awaiter: "close-awaiter", awaited: "close-wait" },
    });
    await network.send({
      kind: "task.create",
      head: HEAD,
      data: {
        pid: "close-pid",
        ttl: 30_000,
        action: {
          kind: "promise.create",
          head: HEAD,
          data: {
            id: "close-task",
            timeoutAt: Date.now() + 60_000,
            param: defaultCodec.encode([]),
            tags: {
              "workflow:fn": "close",
              "workflow:target": "workers.close",
            },
          },
        },
      },
    });
    await network.send({
      kind: "schedule.create",
      head: HEAD,
      data: {
        id: "close-schedule",
        cron: "0 0 * * *",
        promiseId: "close-scheduled",
        promiseTimeout: 60_000,
      },
    });
    await network.subscribe("close-inbox", () => undefined);
    const beforeClose = network.resourceCountsForTest();
    expect(beforeClose.listenerAddresses).toBe(1);
    expect(network.resourceCountsForTest().subscriptions).toBe(1);
    expect(beforeClose.promises).toBe(3);
    expect(beforeClose.tasks).toBe(1);
    expect(beforeClose.schedules).toBe(1);
    expect(beforeClose.callbackAddresses).toBe(1);
    await network.close();
    const localAfter = network.resourceCountsForTest();
    const fixture = loadResourceBoundsFixture();
    measured("network_close", localAfter);
    expect(localAfter).toEqual(fixture.offline.networkClose);

    const trace = new SuspensionTrace();
    const client = Client.local({ group: "resource-close", trace });
    client.register("child", async (_ctx, value: unknown) => value);
    client.register("parent", function* (ctx: any, value: unknown) {
      return yield* ctx.rpc("child", value);
    });
    await runSuspendResumeCycles(client, trace, "close-cycle", 1);
    expect(backendCounts(client).promises).toBeGreaterThan(0);
    await client.close();
    const clientAfter = client.resourceCountsForTest();
    measured("client_close", clientAfter);
    expect(clientAfter).toEqual(fixture.offline.clientClose);

    const statusListeners = new Set<(status: NetworkStatus) => void>();
    const fakeNats = {
      onStatus(listener: (status: NetworkStatus) => void) {
        statusListeners.add(listener);
        return () => statusListeners.delete(listener);
      },
      close: async () => undefined,
      resourceCountsForTest: () => ({
        replySubscriptions: 0,
        subscriptions: 0,
        statusListeners: statusListeners.size,
        statusLoops: 0,
      }),
    } as unknown as NatsNetwork;
    const connect = new ConnectNetwork(fakeNats, "http://127.0.0.1:1", "close-connect");
    connect.onStatus(() => undefined);
    expect(statusListeners.size).toBe(1);
    expect(connect.resourceCountsForTest().statusListeners).toBe(1);
    await connect.close();
    measured("connect_close", {
      statusListeners: statusListeners.size,
      counts: connect.resourceCountsForTest(),
    });
    expect(statusListeners.size).toBe(0);
    expect(connect.resourceCountsForTest()).toEqual({
      statusListeners: 0,
      httpRequests: 0,
      httpTimers: 0,
      nats: {
        replySubscriptions: 0,
        subscriptions: 0,
        statusListeners: 0,
        statusLoops: 0,
      },
    });

    const natsStatusListeners = new Set<NetworkStatus>();
    let releaseStatus!: () => void;
    const statusClosed = new Promise<void>((resolve) => {
      releaseStatus = resolve;
    });
    const fakeConnection = {
      drain: async () => releaseStatus(),
      status: async function* () {
        await statusClosed;
        await new Promise((resolve) => setTimeout(resolve, 5));
      },
      subscribe: () => {
        throw new Error("unused");
      },
      publish: () => undefined,
      flush: async () => undefined,
    };
    const nats = new (NatsNetwork as unknown as new (
      connection: unknown,
      origin: string,
    ) => NatsNetwork)(fakeConnection, "close-nats");
    nats.onStatus((status) => natsStatusListeners.add(status));
    expect(nats.resourceCountsForTest().statusListeners).toBe(1);
    expect(nats.resourceCountsForTest().statusLoops).toBe(1);
    await nats.close();
    measured("nats_close", nats.resourceCountsForTest());
    expect(nats.resourceCountsForTest()).toEqual({
      replySubscriptions: 0,
      subscriptions: 0,
      statusListeners: 0,
      statusLoops: 0,
    });
    expect(natsStatusListeners.size).toBe(0);
  });
});
