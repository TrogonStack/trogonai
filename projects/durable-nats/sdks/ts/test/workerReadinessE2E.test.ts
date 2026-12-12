/**
 * Worker readiness across a real NATS restart.
 *
 * Skipped unless DURABLE_NATS_E2E=1. Requires Docker and the
 * ../../../target/debug/durable-nats binary.
 */

import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { randomUUID } from "node:crypto";
import { Client, Worker, defaultCodec } from "../src/index.js";
import { waitForJetStream } from "./helpers/e2e.js";
import { createLiveRun } from "./helpers/liveHarness.ts";

const E2E = process.env["DURABLE_NATS_E2E"] === "1";

describe.skipIf(!E2E)("worker readiness e2e", () => {
  const live = createLiveRun();
  let client: Client | undefined;
  let worker: Worker | undefined;
  let natsUrl = "";

  beforeAll(async () => {
    const engine = await live.start();
    if (!engine) return;
    natsUrl = engine.natsUrl;
    const group = `readiness-${randomUUID()}`;

    client = await Client.connect({
      natsUrl: engine.natsUrl,
      httpUrl: engine.httpUrl,
      group,
      origin: group,
    });
    worker = await Worker.connect({
      url: engine.natsUrl,
      group,
      pid: "readiness-worker",
      ttl: 1_000,
      origin: group,
      requiredCapabilities: ["engine.info.v1"],
    });
    worker.register("echo", async (_ctx, value: unknown) => value);
    await worker.start();
    await vi.waitFor(() => {
      expect(worker?.readiness()).toEqual({ state: "healthy" });
    }, { timeout: 20_000, interval: 50 });
  }, 120_000);

  beforeEach((context) => live.skipIfUnavailable(context));

  afterAll(async () => {
    await worker?.stop();
    await client?.close();
    await live.close();
  }, 60_000);

  it("goes degraded then healthy across a NATS restart and completes work", async (context) => {
    if (live.harness?.profile === "existing") {
      context.skip("existing broker profile cannot restart a broker it does not own");
    }
    const activeWorker = worker!;
    const activeClient = client!;

    await live.harness?.stopBroker();
    await vi.waitFor(() => {
      expect(activeWorker.readiness()).toEqual({
        state: "degraded",
        transport: "delivery",
      });
    }, { timeout: 20_000, interval: 50 });

    await live.harness?.startBroker();
    await waitForJetStream(natsUrl);
    await vi.waitFor(() => {
      expect(activeWorker.readiness()).toEqual({ state: "healthy" });
    }, { timeout: 60_000, interval: 100 });

    const runId = `readiness-${randomUUID()}`;
    await activeClient.workflows.start<string>(runId, "echo", ["hello"]);
    await vi.waitFor(async () => {
      const promise = await activeClient.promises.get(runId);
      expect(promise.state).toBe("resolved");
    }, { timeout: 30_000, interval: 100 });

    const settled = await activeClient.promises.get(runId);
    expect(defaultCodec.decode(settled.value)).toBe("hello");
    expect(activeWorker.readiness()).toEqual({ state: "healthy" });
  }, 120_000);
});
