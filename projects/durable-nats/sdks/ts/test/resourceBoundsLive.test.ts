import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import {
  Client,
  Worker,
} from "../src/index.js";
import type { ClientResourceCounts } from "../src/client.js";
import type { NatsNetworkResourceCounts } from "../src/network.js";
import type { WorkerResourceCounts } from "../src/worker.js";
import { createLiveRun } from "./helpers/liveHarness.ts";
import { loadResourceBoundsFixture } from "./helpers/resourceBoundsFixture.ts";

const E2E = process.env["DURABLE_NATS_E2E"] === "1";
const MEASURE = process.env["DURABLE_RESOURCE_BOUNDS_MEASURE"] === "1";

function measured(label: string, value: unknown): void {
  if (MEASURE) console.error(`MEASURED ${label} ${JSON.stringify(value)}`);
}

interface TransportSnapshot {
  replySubscriptions: number;
  subscriptions: number;
  statusListeners: number;
  statusLoops: number;
}

interface LiveSnapshot {
  client: {
    activeLocalRuns: number;
    waits: ClientResourceCounts["waits"];
    httpRequests: number;
    httpTimers: number;
    nats: TransportSnapshot | undefined;
  };
  worker: Omit<WorkerResourceCounts, "network"> & {
    nats: TransportSnapshot | undefined;
  };
}

function transportSnapshot(
  counts: NatsNetworkResourceCounts | undefined,
): TransportSnapshot | undefined {
  if (counts === undefined) return undefined;
  return {
    replySubscriptions: counts.replySubscriptions,
    subscriptions: counts.subscriptions,
    statusListeners: counts.statusListeners,
    statusLoops: counts.statusLoops,
  };
}

function snapshot(client: Client, worker: Worker): LiveSnapshot {
  const clientCounts = client.resourceCountsForTest();
  const workerCounts = worker.resourceCountsForTest();
  const clientNetwork = clientCounts.network;
  if (clientNetwork !== undefined && !("httpRequests" in clientNetwork)) {
    throw new Error("connected client must expose ConnectNetwork counts");
  }
  const workerNetwork = workerCounts.network;
  if (workerNetwork !== undefined && !("replySubscriptions" in workerNetwork)) {
    throw new Error("connected worker must expose NatsNetwork counts");
  }
  const { network: _workerNetwork, ...workerRest } = workerCounts;
  return {
    client: {
      activeLocalRuns: clientCounts.activeLocalRuns,
      waits: clientCounts.waits,
      httpRequests: clientNetwork?.httpRequests ?? 0,
      httpTimers: clientNetwork?.httpTimers ?? 0,
      nats: transportSnapshot(clientNetwork?.nats),
    },
    worker: {
      ...workerRest,
      nats: transportSnapshot(workerNetwork),
    },
  };
}

async function waitForQuiescence(client: Client, worker: Worker): Promise<void> {
  await vi.waitFor(() => {
    const counts = snapshot(client, worker);
    expect(counts.worker.probeInFlight).toBe(0);
    expect(counts.worker.heartbeatLoops).toBe(0);
    expect(counts.worker.pendingHeartbeats).toBe(0);
    expect(counts.worker.inFlight).toBe(0);
    expect(counts.worker.heldDeliveries).toBe(0);
    expect(counts.worker.activeDeliveries).toBe(0);
    expect(counts.worker.admissionWaiters).toBe(0);
    expect(counts.worker.runningHandlers).toBe(0);
    expect(counts.client.httpRequests).toBe(0);
    expect(counts.client.httpTimers).toBe(0);
    expect(counts.client.nats?.replySubscriptions).toBe(0);
    expect(counts.worker.nats?.replySubscriptions).toBe(0);
    expect(counts.client.waits.activeResultWaits).toBe(0);
    expect(counts.client.waits.resultWaitTimers).toBe(0);
    expect(counts.client.waits.pollTimers).toBe(0);
    expect(counts.client.waits.listenerSubscriptions).toBe(0);
  }, { timeout: 10_000, interval: 25 });
}

describe.skipIf(!E2E)("live SDK resource bounds", () => {
  const live = createLiveRun();
  let client: Client | undefined;
  let worker: Worker | undefined;

  beforeAll(async () => {
    const engine = await live.start();
    if (!engine) return;
    const group = `resource-live-${engine.runId}`;
    client = await Client.connect({
      natsUrl: engine.natsUrl,
      httpUrl: engine.httpUrl,
      group,
      origin: group,
    });
    worker = await Worker.connect({
      url: engine.natsUrl,
      group,
      pid: "resource-live-worker",
      ttl: 1_000,
      origin: group,
      requiredCapabilities: ["engine.info.v1"],
    });
    worker.register("resource-child", async (_ctx, value: unknown) => value);
    worker.register("resource-parent", function* (ctx: any, value: unknown) {
      const child = yield* ctx.rpc("resource-child", value);
      return child;
    });
    await worker.start();
    await vi.waitFor(
      () => expect(worker?.readiness()).toEqual({ state: "healthy" }),
      { timeout: 20_000, interval: 50 },
    );
  }, 120_000);

  beforeEach((context) => live.skipIfUnavailable(context));

  afterAll(async () => {
    await worker?.stop();
    await client?.close();
    await live.close();
  }, 60_000);

  async function runCycles(prefix: string, count: number): Promise<void> {
    for (let index = 0; index < count; index++) {
      const id = `${prefix}-${index}`;
      const handle = await client!.workflows.start(id, "resource-parent", [index]);
      await expect(handle.result({ timeoutMs: 30_000 })).resolves.toBe(index);
    }
    await waitForQuiescence(client!, worker!);
  }

  it("returns to the starting SDK resource counts after N and 2N cycles", async () => {
    const fixture = loadResourceBoundsFixture();
    await runCycles("resource-live-warm", 1);
    const before = snapshot(client!, worker!);

    await runCycles("resource-live-n", fixture.workload.liveCyclesN);
    const atN = snapshot(client!, worker!);
    await runCycles(
      "resource-live-2n",
      fixture.workload.liveCycles2N - fixture.workload.liveCyclesN,
    );
    const at2N = snapshot(client!, worker!);

    measured("live_resource_bounds", { before, atN, at2N });
    expect(before).toEqual(fixture.live.before);
    expect(atN).toEqual(fixture.live.atN);
    expect(at2N).toEqual(fixture.live.at2N);

    await worker!.stop();
    const workerAfterStop = worker!.resourceCountsForTest();
    await client!.close();
    const clientAfterClose = client!.resourceCountsForTest();
    worker = undefined;
    client = undefined;
    measured("live_closed", { workerAfterStop, clientAfterClose });

    expect(workerAfterStop).toEqual(fixture.live.workerAfterStop);
    expect(clientAfterClose).toEqual(fixture.live.clientAfterClose);
  }, 120_000);
});
