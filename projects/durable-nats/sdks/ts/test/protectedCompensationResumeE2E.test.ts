/**
 * Live protected compensation resume acceptance.
 *
 * Enable with DURABLE_NATS_E2E=1 and
 * DURABLE_NATS_E2E_BINARY=/path/to/durable-nats.
 */

import { randomUUID } from "node:crypto";
import { describe, expect, it, vi } from "vitest";
import {
  Client,
  CompensationPlan,
  Never,
  PayloadProtection,
  ProtectedFailureError,
  Worker,
  type Context,
} from "../src/index.js";
import { withLiveEngine } from "./helpers/liveHarness.ts";

const E2E = process.env["DURABLE_NATS_E2E"] === "1";

function key(value: number): Uint8Array {
  return new Uint8Array(32).fill(value);
}

function protection(origin: string): PayloadProtection {
  return new PayloadProtection({
    origins: {
      [origin]: {
        current: "k2",
        keys: {
          k2: { encryptionKey: key(3), fingerprintKey: key(4) },
        },
      },
    },
  });
}

describe.skipIf(!E2E)("protected compensation resume e2e", () => {
  it("finishes compensation after a worker dies after begin", async (context) => {
    await withLiveEngine(context, async (engine) => {
      const group = `protected-comp-resume-${randomUUID()}`;
      const origin = group;
      const protectedConfig = protection(origin);
      const client = await Client.connect({
        natsUrl: engine.natsUrl,
        httpUrl: engine.httpUrl,
        group,
        origin,
        payloadProtection: protectedConfig,
      });
      const runId = `protected-comp-resume-${randomUUID()}`;
      const gateId = `release-gate-${randomUUID()}`;
      const sentinel = `LIVE-RESUME-${randomUUID()}`;
      const reserve = () => "seat";
      const charge = () => {
        throw new Error(sentinel);
      };
      const release = function* (ctx: Context): Generator<any, unknown, unknown> {
        yield* ctx.waitFor(gateId, { timeoutMs: 120_000 });
      };
      const workflow = function* (ctx: Context): Generator<any, unknown, unknown> {
        const reserveChildId = ctx.nextChildId();
        yield* ctx.step(reserve);
        const chargeChildId = ctx.nextChildId();
        try {
          yield* ctx.step(charge);
        } catch (failure) {
          const plan = CompensationPlan.empty().add({
            actionKey: "release",
            targetChildId: reserveChildId,
            run: release,
          });
          return yield* ctx.compensate(plan, {
            failure,
            failureChildId: chargeChildId,
          });
        }
        return "booked";
      };
      const connectWorker = (pid: string) =>
        Worker.connect({
          url: engine.natsUrl,
          group,
          pid,
          origin,
          ttl: 1_000,
          payloadProtection: protectedConfig,
        });
      const register = (worker: Worker) => {
        worker.register("reserve", reserve);
        worker.register("charge", charge, { retry: new Never() });
        worker.register("release", release);
        worker.register("workflow", workflow, { retry: new Never() });
      };

      let worker = await connectWorker("resume-worker-a");
      register(worker);
      await worker.start();
      try {
        const handle = await client.workflows.start(runId, "workflow", []);
        await vi.waitFor(async () => {
          const record = (await client.getCompensation(runId)).record;
          expect(record.actions[0]?.externalWaitId).toBe(gateId);
        }, { timeout: 30_000, interval: 100 });
        const stored = (await client.getCompensation(runId)).record.originalFailure;
        await worker.stop({ timeoutMs: 500 });

        worker = await connectWorker("resume-worker-b");
        register(worker);
        await worker.start();
        await client.promises.resolve(gateId, "released");

        const result = await handle.result({ timeoutMs: 60_000 }).catch(
          (caught: unknown) => caught,
        );
        expect(result).toBeInstanceOf(ProtectedFailureError);
        const record = (await client.getCompensation(runId)).record;
        expect(record.outcome).toBe("completed");
        expect(record.originalFailure.value).toEqual(stored.value);
        expect(
          record.actions[0]?.reports.some(
            (report) => report.pid === "resume-worker-b",
          ),
        ).toBe(true);
      } finally {
        await worker.stop({ timeoutMs: 500 });
        await client.close();
      }
    });
  }, 120_000);
});
