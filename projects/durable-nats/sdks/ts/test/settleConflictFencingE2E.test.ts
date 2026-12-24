/**
 * A worker fenced by the engine execution limit leaves the task to its peer.
 *
 * Skipped unless DURABLE_NATS_E2E=1. Requires Docker and the
 * target/debug/durable-nats binary.
 */

import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { randomUUID } from "node:crypto";
import {
  Client,
  NatsNetwork,
  Worker,
  defaultCodec,
} from "../src/index.js";
import type { NetworkRequestOptions } from "../src/network.js";
import type {
  RequestEnvelope,
  ResponseEnvelope,
  Task,
} from "../src/wire.js";
import { sleep } from "./helpers/e2e.js";
import { createLiveRun } from "./helpers/liveHarness.ts";

const E2E = process.env["DURABLE_NATS_E2E"] === "1";
const HEAD = { corrId: "", version: "" };

function conflict(): Error {
  return Object.assign(new Error("status 409: conflict"), { status: 409 });
}

describe.skipIf(!E2E)("execution-limit settlement fencing", () => {
  const live = createLiveRun({
    extraArgs: ["--retry-ttl", "500", "--task-execution-limit", "1500"],
  });
  let client: Client | undefined;
  let slowWorker: Worker | undefined;
  let fastWorker: Worker | undefined;
  let natsUrl = "";

  beforeAll(async () => {
    const engine = await live.start();
    if (!engine) return;
    natsUrl = engine.natsUrl;
    const group = `settle-fencing-${randomUUID()}`;
    client = await Client.connect({
      natsUrl: engine.natsUrl,
      httpUrl: engine.httpUrl,
      group,
      origin: group,
    });
  }, 120_000);

  beforeEach((context) => live.skipIfUnavailable(context));

  afterAll(async () => {
    await slowWorker?.stop();
    await fastWorker?.stop();
    await client?.close();
    await live.close();
  }, 60_000);

  it("lets the replacement settle once and stops the fenced worker", async () => {
    const group = client!.group;
    const origin = client!.origin;
    let slowStarted = false;
    let slowHandlerCalls = 0;
    let slowStepCalls = 0;
    let markSlowStarted: () => void = () => undefined;
    const slowStartedSignal = new Promise<void>((resolve) => {
      markSlowStarted = resolve;
    });

    const slowNetwork = await NatsNetwork.connect({ url: natsUrl }, origin);
    let slowFulfillConflict = false;
    let slowHeartbeats = 0;
    const originalSlowSend = slowNetwork.send.bind(slowNetwork);
    slowNetwork.send = async <D, R>(
      env: RequestEnvelope<D>,
      options?: NetworkRequestOptions,
    ): Promise<ResponseEnvelope<R>> => {
      if (env.kind === "task.acquire" && slowStarted) {
        // Leave the redelivery for the replacement worker.
        throw conflict();
      }
      if (env.kind === "task.heartbeat") slowHeartbeats++;
      try {
        return await originalSlowSend<D, R>(env, options);
      } catch (error) {
        if (
          env.kind === "task.fulfill" &&
          (error as { response?: { head?: { status?: number } } }).response?.head?.status === 409
        ) {
          slowFulfillConflict = true;
        }
        throw error;
      }
    };

    slowWorker = Worker.createLocal(slowNetwork, group, "worker-slow", { ttl: 1_000 });
    slowWorker.register("work", function* (ctx) {
      slowHandlerCalls++;
      const value = yield* ctx.step(async () => {
        slowStepCalls++;
        slowStarted = true;
        markSlowStarted();
        await sleep(3_000);
        return "A";
      });
      return value;
    });
    await slowWorker.start();

    const runId = `settle-fencing-${randomUUID()}`;
    const handle = await client!.workflows.start<string>(runId, "work", []);
    await slowStartedSignal;

    let fastHandlerCalls = 0;
    let fastFulfills = 0;
    const fastNetwork = await NatsNetwork.connect({ url: natsUrl }, origin);
    const originalFastSend = fastNetwork.send.bind(fastNetwork);
    fastNetwork.send = async <D, R>(
      env: RequestEnvelope<D>,
      options?: NetworkRequestOptions,
    ): Promise<ResponseEnvelope<R>> => {
      const response = await originalFastSend<D, R>(env, options);
      if (env.kind === "task.fulfill" && response.head.status === 200) fastFulfills++;
      return response;
    };
    fastWorker = Worker.createLocal(fastNetwork, group, "worker-fast", { ttl: 1_000 });
    fastWorker.register("work", function* (ctx) {
      fastHandlerCalls++;
      const value = yield* ctx.step(async () => "B");
      return value;
    });
    await fastWorker.start();

    await expect(
      handle.result({ timeoutMs: 20_000 }),
    ).resolves.toBe("B");
    await vi.waitFor(
      () => {
        expect(slowFulfillConflict).toBe(true);
      },
      { timeout: 10_000, interval: 25 },
    );

    expect(slowHandlerCalls).toBe(1);
    expect(slowStepCalls).toBe(1);
    expect(fastHandlerCalls).toBe(1);
    expect(fastFulfills).toBe(1);

    const settled = await client!.promises.get(runId);
    expect(settled.state).toBe("resolved");
    expect(defaultCodec.decode(settled.value)).toBe("B");

    const task = (
      await fastNetwork.send<{ id: string }, { task: Task }>({
        kind: "task.get",
        head: HEAD,
        data: { id: runId },
      })
    ).data.task;
    expect(task.state).toBe("fulfilled");
    expect(task.version).toBeGreaterThanOrEqual(2);

    const heartbeatsAtConflict = slowHeartbeats;
    await sleep(2_200);
    expect(slowHeartbeats).toBe(heartbeatsAtConflict);
  }, 30_000);
});
