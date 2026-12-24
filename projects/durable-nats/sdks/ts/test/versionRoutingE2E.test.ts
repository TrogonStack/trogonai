import { randomUUID } from "node:crypto";

import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import { Client } from "../src/client.js";
import { defaultCodec } from "../src/codec.js";
import type { Context } from "../src/context.js";
import type { Effect } from "../src/coroutine.js";
import { NatsNetwork, type Network } from "../src/network.js";
import { Worker } from "../src/worker.js";
import type { Task } from "../src/wire.js";
import { createLiveRun, type LiveEngine } from "./helpers/liveHarness.js";

const E2E = process.env["DURABLE_NATS_E2E"] === "1";
const HEAD = { corrId: "", version: "" };

async function taskGet(client: Client, id: string): Promise<Task> {
  const network = (client as unknown as { network: Network }).network;
  const response = await network.send<{ id: string }, { task: Task }>({
    kind: "task.get",
    head: HEAD,
    data: { id },
  });
  return response.data.task;
}

function startOptions(version: string): { version: string } {
  return { version };
}

describe.skipIf(!E2E)("function version routing live", () => {
  const live = createLiveRun();
  let engine: LiveEngine | undefined;
  const workers = new Set<Worker>();
  const clients = new Set<Client>();

  beforeAll(async () => {
    engine = await live.start();
  }, 120_000);

  afterAll(async () => {
    await live.close();
  }, 60_000);

  beforeEach((context) => {
    live.skipIfUnavailable(context);
  });

  afterEach(async () => {
    for (const worker of workers) {
      await worker.stop().catch(() => undefined);
    }
    workers.clear();
    for (const client of clients) {
      await client.close().catch(() => undefined);
    }
    clients.clear();
  });

  function liveEngine(): LiveEngine {
    if (!engine) throw new Error("live engine is not available");
    return engine;
  }

  async function startWorker(
    group: string,
    origin: string,
    pid: string,
    register: (worker: Worker) => void,
  ): Promise<Worker> {
    const worker = await Worker.connect({
      url: liveEngine().natsUrl,
      group,
      pid,
      ttl: 30_000,
      origin,
    });
    register(worker);
    await worker.start();
    workers.add(worker);
    return worker;
  }

  async function stopWorker(worker: Worker): Promise<void> {
    workers.delete(worker);
    await worker.stop();
  }

  async function connectClient(
    group: string,
    origin: string,
  ): Promise<Client> {
    const client = await Client.connect({
      natsUrl: liveEngine().natsUrl,
      httpUrl: liveEngine().httpUrl,
      group,
      origin,
    });
    clients.add(client);
    return client;
  }

  async function natsClient(
    group: string,
    origin: string,
  ): Promise<Client> {
    const network = await NatsNetwork.connect({ url: liveEngine().natsUrl }, origin);
    const ClientCtor = Client as unknown as new (
      network: Network,
      codec: typeof defaultCodec,
      group: string,
      pid: string,
      trace: unknown,
      origin: string,
    ) => Client;
    const client = new ClientCtor(
      network,
      defaultCodec,
      group,
      `nats-${randomUUID()}`,
      {},
      origin,
    );
    clients.add(client);
    return client;
  }

  async function runResumeScenario(
    transport: "nats" | "connect",
  ): Promise<void> {
    const group = `resume-${transport}-${randomUUID()}`;
    const origin = group;
    const runId = `run-${randomUUID()}`;
    const waitId = `${runId}/approval`;
    const ledger: string[] = [];

    const initial = await startWorker(group, origin, "initial", (worker) => {
      worker.register("work", function* (ctx: Context): Generator<Effect, string, unknown> {
        ledger.push("initial");
        return yield* ctx.external<string>(waitId);
      }, startOptions("v1"));
    });

    const client = transport === "nats"
      ? await natsClient(group, origin)
      : await connectClient(group, origin);
    const handle = await client.workflows.start(runId, "work", [], startOptions("v1"));

    await vi.waitFor(async () => {
      expect((await taskGet(client, runId)).state).toBe("suspended");
    }, { timeout: 15_000, interval: 50 });
    await stopWorker(initial);

    await client.waits.resolve(waitId, "approved");

    const v1 = await startWorker(group, origin, "v1-resume", (worker) => {
      worker.register("work", function* (ctx: Context): Generator<Effect, string, unknown> {
        ledger.push("v1");
        return yield* ctx.external<string>(waitId);
      }, startOptions("v1"));
    });
    const v2 = await startWorker(group, origin, "v2-only", (worker) => {
      worker.register("work", async () => {
        ledger.push("v2");
        return "v2";
      }, startOptions("v2"));
    });

    await vi.waitFor(async () => {
      expect((await client.promises.get(runId)).state).toBe("resolved");
    }, { timeout: 15_000, interval: 50 });

    expect(ledger.filter((entry) => entry === "v1")).toHaveLength(1);
    expect(ledger).not.toContain("v2");
    await expect(handle.result()).resolves.toBe("approved");
    await stopWorker(v1);
    await stopWorker(v2);
  }

  it("v1 resume in a mixed fleet runs once on v1 and never on v2 over NATS", async () => {
    await runResumeScenario("nats");
  }, 60_000);

  it("v1 resume in a mixed fleet runs once on v1 and never on v2 over Connect", async () => {
    await runResumeScenario("connect");
  }, 60_000);

  it("a parked task means no compatible claimant has acquired the dispatch and announce wakes it", async () => {
    const group = `parked-${randomUUID()}`;
    const origin = group;
    const runId = `run-${randomUUID()}`;
    const childId = `${runId}.0`;
    const childRuns: string[] = [];

    const v1 = await startWorker(group, origin, "v1", (worker) => {
      worker.register("parent", function* (ctx: Context): Generator<Effect, unknown, unknown> {
        return yield* ctx.with({ version: "v2" }).rpc("child", { value: 1 });
      }, startOptions("v1"));
    });
    const client = await connectClient(group, origin);
    await client.workflows.start(runId, "parent", [], startOptions("v1"));

    const parked = await vi.waitFor(async () => {
      const task = await taskGet(client, childId);
      expect(task.state).toBe("pending");
      expect(task.version).toBe(0);
      expect(task.parked).toMatchObject({
        reason: "version_unavailable",
        function: "child",
        version: "v2",
        subject: `nats://workers.${group}.v2`,
      });
      return task;
    }, { timeout: 15_000, interval: 50 });
    expect(parked.parked?.dispatchCount).toBeGreaterThanOrEqual(1);

    const startedAt = Date.now();
    const v2 = await startWorker(group, origin, "v2", (worker) => {
      worker.register("child", async () => {
        childRuns.push("v2");
        return 42;
      }, startOptions("v2"));
    });
    await vi.waitFor(async () => {
      expect((await client.promises.get(runId)).state).toBe("resolved");
    }, { timeout: 15_000, interval: 50 });

    expect(Date.now() - startedAt).toBeLessThan(15_000);
    expect(childRuns).toEqual(["v2"]);
    await stopWorker(v1);
    await stopWorker(v2);
  }, 60_000);

  it("incompatible worker does not consume a versioned task", async () => {
    const group = `incompatible-${randomUUID()}`;
    const origin = group;
    const runId = `run-${randomUUID()}`;
    let v1Runs = 0;
    let v2Runs = 0;

    const v2 = await startWorker(group, origin, "v2", (worker) => {
      worker.register("work", async () => {
        v2Runs++;
        return "v2";
      }, startOptions("v2"));
    });
    const client = await connectClient(group, origin);
    await client.workflows.start(runId, "work", [], startOptions("v1"));

    const offered = await vi.waitFor(async () => {
      const task = await taskGet(client, runId);
      expect(task.state).toBe("pending");
      expect(task.parked).toMatchObject({
        reason: "version_unavailable",
        version: "v1",
      });
      return task;
    }, { timeout: 15_000, interval: 50 });
    expect(offered.version).toBe(0);
    expect(offered.attempt).toBeUndefined();

    await new Promise((resolve) => setTimeout(resolve, 250));
    expect(v2Runs).toBe(0);
    expect((await client.promises.get(runId)).state).toBe("pending");
    expect((await taskGet(client, runId)).version).toBe(0);

    const v1 = await startWorker(group, origin, "v1", (worker) => {
      worker.register("work", async () => {
        v1Runs++;
        return "v1";
      }, startOptions("v1"));
    });
    await vi.waitFor(async () => {
      expect((await client.promises.get(runId)).state).toBe("resolved");
    }, { timeout: 15_000, interval: 50 });
    expect(v1Runs).toBe(1);
    expect(v2Runs).toBe(0);
    await stopWorker(v1);
    await stopWorker(v2);
  }, 60_000);

  it("a versioned run is never delivered to the legacy worker", async () => {
    const group = `legacy-${randomUUID()}`;
    const origin = group;
    const legacyRuns: string[] = [];
    const versionedRuns: string[] = [];

    const legacy = await startWorker(group, origin, "legacy", (worker) => {
      worker.register("work", async () => {
        legacyRuns.push("legacy");
        return "legacy";
      });
    });
    const versioned = await startWorker(group, origin, "versioned", (worker) => {
      worker.register("work", async () => {
        versionedRuns.push("v1");
        return "v1";
      }, startOptions("v1"));
    });
    const client = await connectClient(group, origin);

    const legacyRun = `legacy-${randomUUID()}`;
    await client.workflows.start(legacyRun, "work", []);
    await vi.waitFor(async () => {
      expect((await client.promises.get(legacyRun)).state).toBe("resolved");
    }, { timeout: 15_000, interval: 50 });
    expect(legacyRuns).toEqual(["legacy"]);
    expect(versionedRuns).toEqual([]);

    const versionedRun = `versioned-${randomUUID()}`;
    await client.workflows.start(versionedRun, "work", [], startOptions("v1"));
    await vi.waitFor(async () => {
      expect((await client.promises.get(versionedRun)).state).toBe("resolved");
    }, { timeout: 15_000, interval: 50 });
    expect(legacyRuns).toEqual(["legacy"]);
    expect(versionedRuns).toEqual(["v1"]);
    await stopWorker(legacy);
    await stopWorker(versioned);
  }, 60_000);

  it("a version-only worker never subscribes to the legacy subject", async () => {
    const group = `version-only-${randomUUID()}`;
    const origin = group;
    let versionedRuns = 0;

    const versioned = await startWorker(group, origin, "versioned", (worker) => {
      worker.register("work", async () => {
        versionedRuns++;
        return "v1";
      }, startOptions("v1"));
    });
    expect(versioned.subscriptionSubjectsForTest()).toEqual([
      {
        subject: `workers.${group}.v1`,
        queueGroup: "work.v1",
      },
    ]);
    expect(
      versioned.subscriptionSubjectsForTest().some(
        (entry) => entry.subject === `workers.${group}`,
      ),
    ).toBe(false);

    const client = await connectClient(group, origin);
    const legacyRun = `legacy-${randomUUID()}`;
    await client.workflows.start(legacyRun, "work", []);
    await new Promise((resolve) => setTimeout(resolve, 500));
    expect(versionedRuns).toBe(0);
    expect((await client.promises.get(legacyRun)).state).toBe("pending");

    const legacy = await startWorker(group, origin, "legacy", (worker) => {
      worker.register("work", async () => "legacy");
    });
    await vi.waitFor(async () => {
      expect((await client.promises.get(legacyRun)).state).toBe("resolved");
    }, { timeout: 15_000, interval: 50 });
    expect(versionedRuns).toBe(0);
    await stopWorker(legacy);
    await stopWorker(versioned);
  }, 60_000);
});
