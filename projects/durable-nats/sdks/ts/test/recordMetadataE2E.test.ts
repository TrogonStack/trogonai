import { afterAll, beforeAll, beforeEach, describe, expect, it } from "vitest";

import { Client, ConnectNetwork } from "../src/index.js";
import type {
  Task,
  TaskAcquireData,
  TaskCreateData,
  TaskCreateResponse,
} from "../src/wire.js";
import { createLiveRun, type LiveEngine } from "./helpers/liveHarness.ts";

const E2E = process.env["DURABLE_NATS_E2E"] === "1";
const SETTLEMENT_SEQUENCE_CAPABILITY = "promise.settlement_sequence.v1";
const TASK_ATTEMPT_CAPABILITY = "task.attempt.v1";

describe.skipIf(!E2E)("record metadata e2e", () => {
  const live = createLiveRun();
  const group = `record-metadata-${Date.now()}`;
  const target = `nats://workers/${group}`;
  let engine: LiveEngine | undefined;
  let client: Client | undefined;
  let network: ConnectNetwork | undefined;

  beforeAll(async () => {
    engine = await live.start();
    if (!engine) return;
    client = await Client.connect({
      natsUrl: engine.natsUrl,
      httpUrl: engine.httpUrl,
      group,
    });
    network = new ConnectNetwork(engine.natsUrl, engine.httpUrl, group);
  }, 120_000);

  beforeEach((context) => live.skipIfUnavailable(context));

  afterAll(async () => {
    await network?.close();
    await client?.close();
    await live.close();
  });

  it("returns both capabilities and both record fields through the public SDK", async () => {
    const connectInfo = await client!.engineInfo({ retry: false });
    const natsInfo = await client!.engineInfo({ transport: "nats", retry: false });
    for (const info of [connectInfo, natsInfo]) {
      expect(info.capabilities).toContain(SETTLEMENT_SEQUENCE_CAPABILITY);
      expect(info.capabilities).toContain(TASK_ATTEMPT_CAPABILITY);
    }

    const promiseId = `${group}-promise`;
    await client!.promises.create(promiseId, {
      timeoutAt: Date.now() + 60_000,
      param: { source: "metadata" },
    });
    const settled = await client!.promises.resolve(promiseId, { ok: true });
    const fetched = await client!.promises.get(promiseId);
    expect(settled.settlementSeq).toBe(1);
    expect(fetched.settlementSeq).toBe(1);

    const taskId = `${group}-task`;
    const createData: TaskCreateData = {
      pid: "metadata-e2e",
      ttl: 30_000,
      action: {
        kind: "promise.create",
        head: { corrId: "", version: "" },
        data: {
          id: taskId,
          timeoutAt: Date.now() + 60_000,
          tags: { "workflow:target": target },
        },
      },
    };
    const createdResponse = await network!.send<TaskCreateData, TaskCreateResponse>({
      kind: "task.create",
      head: { corrId: "", version: "" },
      data: createData,
    });
    expect(createdResponse.data.task.attempt).toBe(1);

    const released = await network!.send<{ id: string; version: number }, unknown>({
      kind: "task.release",
      head: { corrId: "", version: "" },
      data: { id: taskId, version: createdResponse.data.task.version },
    });
    expect(released.head.status).toBe(200);

    const acquireData: TaskAcquireData = {
      id: taskId,
      version: createdResponse.data.task.version,
      pid: "metadata-e2e",
      ttl: 30_000,
    };
    const acquired = await network!.send<TaskAcquireData, { task: Task }>({
      kind: "task.acquire",
      head: { corrId: "", version: "" },
      data: acquireData,
    });
    expect(acquired.data.task.attempt).toBe(2);

    const halted = await network!.send<{ id: string }, unknown>({
      kind: "task.halt",
      head: { corrId: "", version: "" },
      data: { id: taskId },
    });
    expect(halted.head.status).toBe(200);
    const continued = await network!.send<{ id: string }, unknown>({
      kind: "task.continue",
      head: { corrId: "", version: "" },
      data: { id: taskId },
    });
    expect(continued.head.status).toBe(200);

    const resumed = await network!.send<TaskAcquireData, { task: Task }>({
      kind: "task.acquire",
      head: { corrId: "", version: "" },
      data: { ...acquireData, version: acquired.data.task.version },
    });
    expect(resumed.data.task.attempt).toBe(2);
  }, 120_000);
});
