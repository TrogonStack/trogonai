/**
 * durableSleepE2E.test.ts
 *
 * Real-time durable sleep end-to-end test.
 *
 * Skipped by default. Enable with:
 *   DURABLE_NATS_E2E=1 pnpm test
 *
 * Requirements:
 *   - Docker available (`docker run` directly).
 *   - `../../../target/debug/durable-nats` binary. Build with `cargo build`
 *     in the durable-execution directory.
 *
 * Scenario:
 *   - Spins up nats:2.14.6 via docker run (same pattern as roundTrip.test.ts).
 *   - Spawns the durable-nats server binary.
 *   - Registers a generator that does yield* ctx.sleep(2000) and returns "woke".
 *   - Submits work via Client.workflows.start() (which sends task.create to the server).
 *   - Asserts the workflow completes in 2-10 seconds.
 */

import { describe, it, expect, beforeAll, afterAll, beforeEach, vi } from "vitest";
import { readFile } from "node:fs/promises";
import { randomUUID } from "node:crypto";
import { sleep } from "./helpers/e2e.js";
import type { Context } from "../src/context.js";
import type { Effect } from "../src/coroutine.js";
import { createLiveRun, type LiveEngine } from "./helpers/liveHarness.ts";

const E2E = process.env["DURABLE_NATS_E2E"] === "1";

describe.skipIf(!E2E)("durable sleep e2e", () => {
  const live = createLiveRun();
  let engine: LiveEngine;
  let workerStop: (() => Promise<void>) | undefined;
  let startWorker: (pid: string) => Promise<void>;
  let clientClose: (() => Promise<void>) | undefined;
  let client: import("../src/client.ts").Client;

  const logTail = async (): Promise<string> => {
    try {
      const text = await readFile(engine.logPath, "utf8");
      return text.split(/\r?\n/).slice(-30).join("\n");
    } catch {
      return "";
    }
  };

  afterAll(async () => {
    await clientClose?.();
    await workerStop?.();
    await live.close();
  }, 60_000);

  beforeAll(async () => {
    const started = await live.start();
    if (!started) return;
    engine = started;

    const { Client } = await import("../src/client.js");
    const { Worker } = await import("../src/worker.js");

    const sharedOrigin = "sleep-e2e-client";
    try {
      client = await Client.connect({
        natsUrl: engine.natsUrl,
        httpUrl: engine.httpUrl,
        group: "sleep-workers",
        origin: sharedOrigin,
      });
      clientClose = () => client.close();
    } catch (err) {
      console.error("Client connect failed. Server logs:\n", await logTail());
      throw err;
    }

    startWorker = async (pid: string) => {
      const worker = await Worker.connect({
        url: engine.natsUrl, group: "sleep-workers", pid, ttl: 30_000, origin: sharedOrigin,
      });
      workerStop = () => worker.stop();
      worker.register("sleeper", function* (ctx: Context): Generator<Effect, string, unknown> {
        yield* ctx.sleep(2000);
        return "woke";
      });
      worker.register("approval", function* (ctx: Context, waitId: unknown) {
        return yield* ctx.external<string>(String(waitId));
      });
      await worker.start();
    };
    await startWorker("sleep-worker-pid");
  }, 120_000);

  beforeEach((context) => live.skipIfUnavailable(context));

  it("generator with ctx.sleep(2000) completes in 2-10 seconds", async () => {
    // Submit the workflow via Client.workflows.start(), which sends task.create to the server
    // on the client's origin partition. The worker picks up the execute message,
    // runs the generator, suspends on ctx.sleep(2000), and resumes after the timer.
    const promiseId = `sleep-e2e-${Date.now()}`;
    const startMs = Date.now();

    let handle: Awaited<ReturnType<typeof client.run>>;
    try {
      handle = await client.run(promiseId, "sleeper", [], {
        timeoutAt: Date.now() + 30_000,
      });
    } catch (err) {
      console.error("client.run() failed. Server logs:\n", await logTail());
      throw err;
    }

    // Poll until the promise settles (should take ~2s due to durable sleep).
    let result: unknown;
    for (let i = 0; i < 20; i++) {
      await sleep(500);
      const p = await client.promises.get(handle.id);
      if (p.state === "resolved") {
        const { defaultCodec } = await import("../src/codec.js");
        result = defaultCodec.decode(p.value);
        break;
      }
      if (p.state !== "pending") {
        console.error(
          `Promise in state "${p.state}". Server logs:\n`,
          await logTail(),
        );
        throw new Error(`Promise settled with unexpected state: ${p.state}`);
      }
    }

    const elapsedMs = Date.now() - startMs;

    if (result === undefined) {
      console.error("Server logs:\n", await logTail());
      throw new Error("Promise did not settle within 10 seconds");
    }

    expect(result).toBe("woke");
    expect(elapsedMs).toBeGreaterThanOrEqual(1500); // at least ~2s
    expect(elapsedMs).toBeLessThan(10_000);         // not more than 10s

  }, 30_000);
  it("recovers an order settled while its approval worker is offline", async () => {
    const runId = randomUUID();
    const approvalId = runId + "/approval";
    const order = await client.workflows.start<string>(runId, "approval", [approvalId]);
    await vi.waitFor(async () => {
      expect((await client.waits.get(approvalId)).state).toBe("pending");
    }, { timeout: 10_000 });

    await workerStop?.();
    await client.waits.resolve(approvalId, "approved offline");
    await client.waits.reject(approvalId, "later decision");
    expect((await client.workflows.get(runId)).state).toBe("pending");

    await startWorker("replacement-worker");
    await vi.waitFor(async () => {
      expect((await client.workflows.get(runId)).state).toBe("resolved");
    }, { timeout: 15_000 });
    expect(await order.result()).toBe("approved offline");
  }, 30_000);

});
