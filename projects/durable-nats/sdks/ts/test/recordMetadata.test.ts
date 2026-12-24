import { describe, expect, it } from "vitest";

import { reconstructResponse } from "../src/connectNetwork.js";
import { LocalClock, LocalNetwork, decodeReply } from "../src/network.js";
import type {
  DurablePromise,
  PromiseCreateData,
  PromiseSettleData,
  RequestEnvelope,
  Tags,
  Task,
  TaskAcquireData,
  TaskCreateData,
  TaskCreateResponse,
  TaskSuspendData,
  Value,
} from "../src/wire.js";
import { VERSION } from "../src/wire.js";

const HEAD = { corrId: "", version: VERSION };
const TARGET = "workers.metadata";
const encoder = new TextEncoder();

type StoredPromiseProbe = {
  id: string;
  state: DurablePromise["state"];
  param: Value;
  value: Value;
  tags: Tags;
  timeoutAt: number;
  createdAt: number;
  settledAt: number | undefined;
  settlementSeq: number | undefined;
};

type StoredTaskProbe = {
  id: string;
  state: string;
  version: number;
  resumes: string[];
  ttl: number | undefined;
  pid: string | undefined;
  leaseExpiresAt: number | undefined;
  attempt: number | undefined;
  attemptEnded: boolean;
};

function localInternals(network: LocalNetwork): {
  promises: Map<string, StoredPromiseProbe>;
  tasks: Map<string, StoredTaskProbe>;
} {
  return network as unknown as {
    promises: Map<string, StoredPromiseProbe>;
    tasks: Map<string, StoredTaskProbe>;
  };
}

function request<D>(kind: string, data: D): RequestEnvelope<D> {
  return { kind, head: HEAD, data };
}

async function createPromise(
  network: LocalNetwork,
  id: string,
  timeoutAt: number,
  tags: Tags = {},
): Promise<DurablePromise> {
  const response = await network.send<PromiseCreateData, { promise: DurablePromise }>(
    request("promise.create", { id, timeoutAt, tags }),
  );
  return response.data.promise;
}

async function getPromise(network: LocalNetwork, id: string): Promise<DurablePromise> {
  const response = await network.send<{ id: string }, { promise: DurablePromise }>(
    request("promise.get", { id }),
  );
  return response.data.promise;
}

async function settlePromise(
  network: LocalNetwork,
  id: string,
  state: PromiseSettleData["state"] = "resolved",
): Promise<DurablePromise> {
  const response = await network.send<PromiseSettleData, { promise: DurablePromise }>(
    request("promise.settle", { id, state, value: {} }),
  );
  return response.data.promise;
}

async function createTask(
  network: LocalNetwork,
  id: string,
  options: { timeoutAt?: number; ttl?: number; pid?: string } = {},
): Promise<TaskCreateResponse> {
  const response = await network.send<TaskCreateData, TaskCreateResponse>(
    request("task.create", {
      pid: options.pid ?? "metadata-pid",
      ttl: options.ttl ?? 30_000,
      action: {
        kind: "promise.create",
        head: HEAD,
        data: {
          id,
          timeoutAt: options.timeoutAt ?? 100_000,
          tags: { "workflow:target": TARGET },
        },
      },
    }),
  );
  expect(response.head.status).toBe(200);
  return response.data;
}

async function acquireTask(
  network: LocalNetwork,
  id: string,
  version: number,
): Promise<{ task: Task; promise: DurablePromise }> {
  const response = await network.send<
    TaskAcquireData,
    { task: Task; promise: DurablePromise }
  >(
    request("task.acquire", { id, version, pid: "metadata-pid", ttl: 30_000 }),
  );
  return response.data;
}

async function releaseTask(
  network: LocalNetwork,
  id: string,
  version: number,
): Promise<void> {
  const response = await network.send<{ id: string; version: number }, unknown>(
    request("task.release", { id, version }),
  );
  expect(response.head.status).toBe(200);
}

async function suspendTask(
  network: LocalNetwork,
  id: string,
  version: number,
  awaited: string,
): Promise<void> {
  const response = await network.send<TaskSuspendData, unknown>(
    request("task.suspend", {
      id,
      version,
      actions: [
        {
          kind: "promise.register_callback",
          head: HEAD,
          data: { awaiter: id, awaited },
        },
      ],
    }),
  );
  expect(response.head.status).toBe(200);
}

describe("optional record metadata on the wire", () => {
  it("keeps settlementSeq and attempt absent when an older engine omits them", () => {
    const promiseReply = decodeReply<{ promise: DurablePromise }>(
      encoder.encode(JSON.stringify({
        kind: "promise.get",
        head: { corrId: "c", status: 200, version: VERSION },
        data: {
          promise: {
            id: "old-promise",
            state: "resolved",
            param: {},
            value: {},
            tags: {},
            timeoutAt: 100,
            createdAt: 1,
            settledAt: 100,
          },
        },
      })),
    );
    const taskReply = decodeReply<{ task: Task }>(
      encoder.encode(JSON.stringify({
        kind: "task.get",
        head: { corrId: "c", status: 200, version: VERSION },
        data: {
          task: {
            id: "old-task",
            state: "acquired",
            version: 3,
            resumes: [],
            ttl: 5_000,
            pid: "worker-old",
          },
        },
      })),
    );

    expect("settlementSeq" in promiseReply.data.promise).toBe(false);
    expect("attempt" in taskReply.data.task).toBe(false);
    expect(JSON.stringify(promiseReply.data.promise)).not.toContain("settlementSeq");
    expect(JSON.stringify(taskReply.data.task)).not.toContain("attempt");
  });

  it("preserves both counters through the Connect response decoder", () => {
    const response = reconstructResponse("task.acquire", "corr", 200, {
      task: {
        id: "task-1",
        state: "acquired",
        version: 2,
        resumes: [],
        attempt: "7",
      },
      promise: {
        id: "promise-1",
        state: "resolved",
        param: {},
        value: {},
        tags: {},
        timeoutAt: 100,
        createdAt: 1,
        settledAt: 50,
        settlementSeq: "4",
      },
      preload: [],
    });

    const data = response.data as { task: Task; promise: DurablePromise };
    expect(data.task.attempt).toBe(7);
    expect(data.promise.settlementSeq).toBe(4);
  });

  it("preserves both counters through the NATS response decoder", () => {
    const response = decodeReply<{ task: Task; promise: DurablePromise }>(
      encoder.encode(JSON.stringify({
        kind: "task.acquire",
        head: { corrId: "corr", status: 200, version: VERSION },
        data: {
          task: {
            id: "task-nats",
            state: "acquired",
            version: 2,
            resumes: [],
            attempt: 5,
          },
          promise: {
            id: "promise-nats",
            state: "resolved",
            param: {},
            value: {},
            tags: {},
            timeoutAt: 100,
            createdAt: 1,
            settledAt: 50,
            settlementSeq: 6,
          },
          preload: [],
        },
      })),
    );

    expect(response.data.task.attempt).toBe(5);
    expect(response.data.promise.settlementSeq).toBe(6);
  });

  it("does not turn absent Connect counters into zero", () => {
    const response = reconstructResponse("task.acquire", "corr", 200, {
      task: { id: "task-old", state: "acquired", version: 1, resumes: [] },
      promise: {
        id: "promise-old",
        state: "pending",
        param: {},
        value: {},
        tags: {},
        timeoutAt: 100,
        createdAt: 1,
      },
      preload: [],
    });

    const data = response.data as { task: Task; promise: DurablePromise };
    expect("attempt" in data.task).toBe(false);
    expect("settlementSeq" in data.promise).toBe(false);
  });
});

describe("local settlementSeq", () => {
  it("is absent while pending and follows settlement order", async () => {
    const network = new LocalNetwork({ clock: new LocalClock(1_000) });
    await createPromise(network, "first", 10_000);
    await createPromise(network, "second", 10_000);

    expect("settlementSeq" in (await getPromise(network, "first"))).toBe(false);

    const second = await settlePromise(network, "second");
    const first = await settlePromise(network, "first");

    expect(second.settlementSeq).toBe(1);
    expect(first.settlementSeq).toBe(2);
  });

  it("starts at one independently for each local origin", async () => {
    const firstNetwork = new LocalNetwork({ clock: new LocalClock(1_000) });
    const secondNetwork = new LocalNetwork({ clock: new LocalClock(1_000) });
    await createPromise(firstNetwork, "shared-id", 10_000);
    await createPromise(secondNetwork, "shared-id", 10_000);

    const first = await settlePromise(firstNetwork, "shared-id");
    const second = await settlePromise(secondNetwork, "shared-id");

    expect(first.settlementSeq).toBe(1);
    expect(second.settlementSeq).toBe(1);
  });

  it("numbers timeout batches by timeoutAt and then id", async () => {
    const clock = new LocalClock(0);
    const network = new LocalNetwork({ clock });
    await createPromise(network, "b", 100);
    await createPromise(network, "a", 100);
    await createPromise(network, "early", 50);
    await createPromise(network, "c", 100);

    await clock.advanceTo(1_000);

    expect((await getPromise(network, "early")).settlementSeq).toBe(1);
    expect((await getPromise(network, "a")).settlementSeq).toBe(2);
    expect((await getPromise(network, "b")).settlementSeq).toBe(3);
    expect((await getPromise(network, "c")).settlementSeq).toBe(4);
  });

  it("numbers every terminal state and a promise created already expired", async () => {
    const clock = new LocalClock(1_000);
    const network = new LocalNetwork({ clock });
    await createPromise(network, "resolved", 10_000);
    await createPromise(network, "rejected", 10_000);
    await createPromise(network, "canceled", 10_000);

    expect((await settlePromise(network, "resolved", "resolved")).settlementSeq).toBe(1);
    expect((await settlePromise(network, "rejected", "rejected")).settlementSeq).toBe(2);
    expect((await settlePromise(network, "canceled", "rejected_canceled")).settlementSeq).toBe(3);

    const expired = await createPromise(network, "expired", 100);
    expect(expired.state).toBe("rejected_timedout");
    expect(expired.settlementSeq).toBe(4);
  });

  it("does not invent a number for a record that was already settled", async () => {
    const network = new LocalNetwork({ clock: new LocalClock(1_000) });
    localInternals(network).promises.set("old", {
      id: "old",
      state: "resolved",
      param: {},
      value: {},
      tags: {},
      timeoutAt: 100,
      createdAt: 1,
      settledAt: 100,
      settlementSeq: undefined,
    });

    const old = await settlePromise(network, "old");
    expect("settlementSeq" in old).toBe(false);

    await createPromise(network, "new", 10_000);
    expect((await settlePromise(network, "new")).settlementSeq).toBe(1);
  });

  it("does not renumber a pending record that already has a sequence", async () => {
    const network = new LocalNetwork({ clock: new LocalClock(1_000) });
    localInternals(network).promises.set("numbered", {
      id: "numbered",
      state: "pending",
      param: {},
      value: {},
      tags: {},
      timeoutAt: 10_000,
      createdAt: 1,
      settledAt: undefined,
      settlementSeq: 7,
    });

    expect((await settlePromise(network, "numbered")).settlementSeq).toBe(7);
    await createPromise(network, "next", 10_000);
    expect((await settlePromise(network, "next")).settlementSeq).toBe(1);
  });
});

describe("local task attempt", () => {
  it("starts at one on task.create and stays absent for an already fulfilled task", async () => {
    const network = new LocalNetwork({ clock: new LocalClock(1_000) });

    const active = await createTask(network, "active", { timeoutAt: 10_000 });
    const fulfilled = await createTask(network, "done", { timeoutAt: 100 });

    expect(active.task.attempt).toBe(1);
    expect("attemptEnded" in active.task).toBe(false);
    expect(fulfilled.task.state).toBe("fulfilled");
    expect("attempt" in fulfilled.task).toBe(false);
  });

  it("starts at one when the first acquisition follows a targeted promise create", async () => {
    const network = new LocalNetwork({ clock: new LocalClock(1_000) });
    await createPromise(network, "targeted", 100_000, { "workflow:target": TARGET });

    const acquired = await acquireTask(network, "targeted", 0);

    expect(acquired.task.version).toBe(1);
    expect(acquired.task.attempt).toBe(1);
  });

  it("increments on acquisition after release", async () => {
    const network = new LocalNetwork({ clock: new LocalClock(1_000) });
    const created = await createTask(network, "released", { timeoutAt: 10_000 });

    await releaseTask(network, "released", created.task.version);
    const acquired = await acquireTask(network, "released", created.task.version);

    expect(acquired.task.attempt).toBe(2);
  });

  it("increments on acquisition after lease expiry", async () => {
    const clock = new LocalClock(1_000);
    const network = new LocalNetwork({ clock });
    const created = await createTask(network, "expired-lease", {
      timeoutAt: 100_000,
      ttl: 100,
    });

    await clock.advanceTo(1_101);
    const acquired = await acquireTask(network, "expired-lease", created.task.version);

    expect(acquired.task.attempt).toBe(2);
  });

  it("keeps the same attempt across suspend and resume", async () => {
    const network = new LocalNetwork({ clock: new LocalClock(1_000) });
    const created = await createTask(network, "suspended", { timeoutAt: 100_000 });
    await createPromise(network, "approval", 100_000, { "workflow:external": "true" });

    await suspendTask(network, "suspended", created.task.version, "approval");
    await settlePromise(network, "approval");
    const acquired = await acquireTask(network, "suspended", created.task.version);

    expect(acquired.task.attempt).toBe(1);
  });

  it("does not advance on duplicate acquire or duplicate task.create", async () => {
    const network = new LocalNetwork({ clock: new LocalClock(1_000) });
    const created = await createTask(network, "duplicate", { timeoutAt: 100_000 });

    await expect(acquireTask(network, "duplicate", created.task.version)).rejects.toMatchObject({
      status: 409,
    });
    await expect(createTask(network, "duplicate", { timeoutAt: 100_000 })).rejects.toMatchObject({
      status: 409,
    });

    await releaseTask(network, "duplicate", created.task.version);
    const acquired = await acquireTask(network, "duplicate", created.task.version);
    expect(acquired.task.attempt).toBe(2);
  });

  it("increments on re-acquisition through task.create after release", async () => {
    const network = new LocalNetwork({ clock: new LocalClock(1_000) });
    const created = await createTask(network, "recreated", { timeoutAt: 100_000 });

    await releaseTask(network, "recreated", created.task.version);
    const recreated = await createTask(network, "recreated", { timeoutAt: 100_000 });

    expect(recreated.task.version).toBe(created.task.version + 1);
    expect(recreated.task.attempt).toBe(2);
  });

  it("starts a pre-change task record at attempt one", async () => {
    const network = new LocalNetwork({ clock: new LocalClock(1_000) });
    await createPromise(network, "legacy-task", 100_000);
    localInternals(network).tasks.set("legacy-task", {
      id: "legacy-task",
      state: "pending",
      version: 3,
      resumes: [],
      ttl: undefined,
      pid: undefined,
      leaseExpiresAt: undefined,
      attempt: undefined,
      attemptEnded: false,
    });

    const acquired = await acquireTask(network, "legacy-task", 3);

    expect(acquired.task.attempt).toBe(1);
  });

  it("reports the local capability flags truthfully", () => {
    const network = new LocalNetwork();

    expect(network.capabilities).toMatchObject({
      promiseSettlementSequence: true,
      taskAttempt: true,
    });
  });
});
