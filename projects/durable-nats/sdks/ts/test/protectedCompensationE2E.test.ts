/**
 * Live protected compensation acceptance.
 *
 * Enable with DURABLE_NATS_E2E=1 and
 * DURABLE_NATS_E2E_BINARY=/path/to/durable-nats.
 */

import { randomUUID } from "node:crypto";
import { describe, expect, it, vi } from "vitest";
import {
  Client,
  CompensationActionUnknownError,
  CompensationPlan,
  Never,
  PayloadProtection,
  ProtectedFailureError,
  ProtectedCodec,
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
          k1: { encryptionKey: key(1), fingerprintKey: key(2), readOnly: true },
          k2: { encryptionKey: key(3), fingerprintKey: key(4) },
        },
      },
    },
  });
}

describe.skipIf(!E2E)("protected compensation e2e", () => {
  it("runs protected compensation and reads unknown markers from sealed failures", async (context) => {
    await withLiveEngine(context, async (engine) => {
      const group = `protected-comp-${randomUUID()}`;
      const origin = group;
      const protectedConfig = protection(origin);
      const protectedCodec = new ProtectedCodec(origin, protectedConfig);
      const client = await Client.connect({
        natsUrl: engine.natsUrl,
        httpUrl: engine.httpUrl,
        group,
        origin,
        payloadProtection: protectedConfig,
      });
      const worker = await Worker.connect({
        url: engine.natsUrl,
        group,
        pid: "protected-comp-worker",
        origin,
        ttl: 1_000,
        payloadProtection: protectedConfig,
      });
      const sentinel = `LIVE-COMP-${randomUUID()}`;
      const reserve = () => "seat";
      const charge = () => {
        throw new Error(sentinel);
      };
      const release = () => undefined;
      const refund = () => {
        throw new CompensationActionUnknownError(
          "provider timed out",
          "provider request timed out",
        );
      };
      const completedWorkflow = function* (ctx: Context): Generator<any, unknown, unknown> {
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
            evidence: "reservation released",
          });
          return yield* ctx.compensate(plan, {
            failure,
            failureChildId: chargeChildId,
          });
        }
        return "booked";
      };
      const unknownWorkflow = function* (ctx: Context): Generator<any, unknown, unknown> {
        const reserveChildId = ctx.nextChildId();
        yield* ctx.step(reserve);
        const chargeChildId = ctx.nextChildId();
        try {
          yield* ctx.step(charge);
        } catch (failure) {
          const plan = CompensationPlan.empty().add({
            actionKey: "refund",
            targetChildId: reserveChildId,
            run: refund,
          });
          return yield* ctx.compensate(plan, {
            failure,
            failureChildId: chargeChildId,
          });
        }
        return "booked";
      };
      worker.register("reserve", reserve);
      worker.register("charge", charge, { retry: new Never() });
      worker.register("release", release);
      worker.register("refund", refund);
      worker.register("completedWorkflow", completedWorkflow, { retry: new Never() });
      worker.register("unknownWorkflow", unknownWorkflow, { retry: new Never() });
      await worker.start();

      try {
        const completedRun = `protected-comp-${randomUUID()}`;
        const completed = await client.workflows.start(
          completedRun,
          "completedWorkflow",
          [],
        );
        const completedFailure = await completed
          .result({ timeoutMs: 30_000 })
          .catch((caught: unknown) => caught);
        expect(completedFailure).toBeInstanceOf(ProtectedFailureError);
        const failure = completedFailure as ProtectedFailureError;
        expect(failure.errorKind).toBe("application");
        expect(failure.reason["message"]).toBe(sentinel);
        const completedRecord = await client.getCompensation(completedRun);
        expect(completedRecord.record.outcome).toBe("completed");
        expect(completedRecord.record.actions[0]?.outcome).toBe("completed");
        const original = completedRecord.record.originalFailure;
        const decodedOriginal = await protectedCodec.decodeAsync(original.value, {
          promiseId: completedRun,
          field: "value",
          outcome: "rejected",
        }) as { message: string };
        expect(decodedOriginal.message).toBe(sentinel);
        const root = await client.promises.get(completedRun);
        expect(root.value.headers?.["durable-nats:key-alias"]).toBe("k2");
        expect(JSON.stringify(root)).not.toContain(sentinel);
        const action = await client.promises.get(
          completedRecord.record.actions[0]!.compensationChildId,
        );
        await expect(protectedCodec.decodeAsync(action.value, {
          promiseId: action.id,
          field: "value",
          outcome: "resolved",
        })).resolves.toBeNull();

        const unknownRun = `protected-comp-unknown-${randomUUID()}`;
        const unknown = await client.workflows.start(
          unknownRun,
          "unknownWorkflow",
          [],
        );
        await unknown.result({ timeoutMs: 30_000 }).catch(() => undefined);
        await vi.waitFor(async () => {
          const current = await client.getCompensation(unknownRun);
          expect(current.record.actions[0]?.outcome).toBe("unknown");
        }, { timeout: 30_000, interval: 100 });
        const unknownRecord = await client.getCompensation(unknownRun);
        const unknownAction = unknownRecord.record.actions[0]!;
        expect(unknownAction.evidence).toBe("provider request timed out");
        const unknownChild = await client.promises.get(
          unknownAction.compensationChildId,
        );
        expect(unknownChild.value.headers?.["workflow:error"]).toBe("application");
        expect(
          unknownChild.value.headers?.["workflow:compensation-outcome"],
        ).toBeUndefined();
        const decoded = await protectedCodec.decodeAsync(unknownChild.value, {
          promiseId: unknownChild.id,
          field: "value",
          outcome: "rejected",
        }) as {
          name: string;
          detail: { compensationOutcome: string; evidence?: string };
        };
        expect(decoded.name).toBe("CompensationActionUnknownError");
        expect(decoded.detail).toEqual({
          compensationOutcome: "unknown",
          evidence: "provider request timed out",
        });
        expect(JSON.stringify(unknownChild)).not.toContain(sentinel);
      } finally {
        await worker.stop({ timeoutMs: 500 });
        await client.close();
      }
    });
  }, 120_000);
});
