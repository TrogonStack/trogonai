/**
 * realWorkflow.test.ts
 *
 * Real-server durable workflow end-to-end test.
 *
 * Exercises:
 *   - Generator workflow: yield* ctx.run(step1, n) -> yield* ctx.sleep(1000) -> result.
 *   - step1: doubles its argument (always succeeds).
 *   - workflow(5) = step1(5)*2 = 10, sleep(1s), return 10.
 *   - Asserts result == 10, elapsed >= 1s (proves durable sleep ran).
 *   - Also verifies the retry mechanism via a plain async "step2" function registered
 *     with maxAttempts=3. step2 fails on attempts 0 and 1, succeeds on 2.
 *     Asserts step2 was called exactly 3 times and returns the correct value.
 *
 * Generator retry IS supported: on coroutine error the worker honors the
 * registered retry policy and calls task.release for re-delivery instead of
 * fulfilling rejected. See worker.ts isGeneratorFunction branch.
 *
 * Enable with: DURABLE_NATS_E2E=1 pnpm test test/realWorkflow.test.ts
 *
 * Requirements:
 *   - Docker available.
 *   - ../../../target/debug/durable-nats binary.
 */

import { describe, it, expect } from "vitest";
import { sleep } from "./helpers/e2e.js";
import type { Context } from "../src/context.js";
import type { Effect } from "../src/coroutine.js";
import { Exponential } from "../src/retry.js";
import { withLiveEngine } from "./helpers/liveHarness.ts";

const E2E = process.env["DURABLE_NATS_E2E"] === "1";

/** Poll a promise until it settles; returns the decoded value. */
async function awaitSettled(
  client: { promises: { get(id: string): Promise<{ state: string; value: unknown }> } },
  id: string,
  codec: { decode(v: unknown): unknown },
  maxAttempts = 120,
): Promise<unknown> {
  for (let i = 0; i < maxAttempts; i++) {
    await sleep(500);
    const p = await client.promises.get(id);
    if (p.state === "resolved") return codec.decode(p.value);
    if (p.state !== "pending") throw new Error(`promise ${id} settled as "${p.state}"`);
  }
  throw new Error(`promise ${id} did not settle after ${maxAttempts} polls`);
}

describe.skipIf(!E2E)("real server durable workflow e2e", () => {
  it(
    "generator: ctx.run + ctx.sleep give correct result with elapsed >= 1s; plain async step2 retries exactly 3 times",
    async (context) => {
      await withLiveEngine(context, async (engine) => {
        const { Client } = await import("../src/client.js");
        const { Worker } = await import("../src/worker.js");
        const { defaultCodec } = await import("../src/codec.js");

        const group = "real-wf-workers";
        const sharedOrigin = "real-wf-client";

        const client = await Client.connect({
          natsUrl: engine.natsUrl,
          httpUrl: engine.httpUrl,
          group,
          origin: sharedOrigin,
        });

        const worker = await Worker.connect({
          url: engine.natsUrl,
          group,
          pid: "real-wf-pid",
          ttl: 30_000,
          origin: sharedOrigin,
        });

        try {
          // step2 call counter (plain async function, retry=3).
          let step2Calls = 0;

          // workflow: generator with step1 * 2, then sleep 1s.
          worker.register(
            "workflow",
            function* (ctx: Context, n: unknown): Generator<Effect, number, unknown> {
              const a: number = yield* ctx.run(
                async (_c: unknown, x: unknown) => (x as number) * 2,
                n,
              );
              yield* ctx.sleep(1000);
              return a;
            } as unknown as (ctx: unknown, ...args: unknown[]) => unknown,
          );

          // step2: plain async function with retry=3; fails on attempts 0 and 1.
          worker.register(
            "step2",
            async (ctx: unknown, x: unknown) => {
              step2Calls++;
              const attempt = (ctx as Context).attempt;
              if (attempt < 2) {
                throw new Error(`step2 failure on attempt ${attempt}`);
              }
              return (x as number) + 1;
            },
            {
              retry: new Exponential({ maxAttempts: 3, baseDelayMs: 100, maxDelayMs: 2_000 }),
            },
          );

          await worker.start();

          // --- Test 1: generator workflow ---
          const wfId = `real-wf-gen-${Date.now()}`;
          const startMs = Date.now();

          const wfHandle = await client.run(wfId, "workflow", [5], {
            timeoutAt: Date.now() + 60_000,
          });

          const wfResult = await awaitSettled(client, wfHandle.id, defaultCodec);
          const elapsedMs = Date.now() - startMs;

          // step1(5) = 10; workflow returns 10 after 1s sleep.
          expect(wfResult).toBe(10);
          expect(elapsedMs).toBeGreaterThanOrEqual(900);

          // --- Test 2: plain async step2 with retry ---
          const s2Id = `real-wf-step2-${Date.now()}`;
          const s2Handle = await client.run(s2Id, "step2", [10], {
            timeoutAt: Date.now() + 60_000,
          });

          const s2Result = await awaitSettled(client, s2Handle.id, defaultCodec);

          expect(s2Result).toBe(11); // 10 + 1
          expect(step2Calls).toBe(3); // 2 failures + 1 success
        } finally {
          await worker.stop();
          await client.close();
        }
      });
    },
    120_000,
  );
});
