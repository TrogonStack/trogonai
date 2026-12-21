/**
 * Live protected payload acceptance.
 *
 * Enable with DURABLE_NATS_E2E=1 and
 * DURABLE_NATS_E2E_BINARY=/path/to/durable-nats.
 */

import { randomUUID } from "node:crypto";
import { describe, expect, it, vi } from "vitest";
import {
  AuthenticationFailed,
  Client,
  CompensationPlan,
  NatsNetwork,
  Never,
  PayloadProtection,
  ProtectedFailureError,
  ProtectedCodec,
  Worker,
  base64UrlEncode,
  type Context,
} from "../src/index.js";
import { VERSION } from "../src/wire.js";
import { withLiveEngine } from "./helpers/liveHarness.ts";

const E2E = process.env["DURABLE_NATS_E2E"] === "1";
const encoder = new TextEncoder();

function key(value: number): Uint8Array {
  return new Uint8Array(32).fill(value);
}

function protection(
  origin: string,
  current: string,
  keys: Record<string, { encryptionKey: Uint8Array; fingerprintKey: Uint8Array; readOnly?: boolean }>,
): PayloadProtection {
  return new PayloadProtection({ origins: { [origin]: { current, keys } } });
}

describe.skipIf(!E2E)("protected payload e2e", () => {
  it("reads the original application failure from a compensated protected root", async (context) => {
    await withLiveEngine(context, async (engine) => {
      const group = `protected-comp-result-${randomUUID()}`;
      const origin = group;
      const protectedConfig = protection(origin, "k2", {
        k1: { encryptionKey: key(1), fingerprintKey: key(2), readOnly: true },
        k2: { encryptionKey: key(3), fingerprintKey: key(4) },
      });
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
        pid: "protected-comp-result-worker",
        origin,
        ttl: 1_000,
        payloadProtection: protectedConfig,
      });
      const sentinel = `LIVE-COMP-RESULT-${randomUUID()}`;
      const reserve = () => "seat";
      const charge = () => {
        throw new Error(sentinel);
      };
      const release = () => undefined;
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
      worker.register("reserve", reserve);
      worker.register("charge", charge, { retry: new Never() });
      worker.register("release", release);
      worker.register("workflow", workflow, { retry: new Never() });
      await worker.start();

      try {
        const runId = `protected-comp-result-${randomUUID()}`;
        const handle = await client.workflows.start(runId, "workflow", []);
        const error = await handle.result({ timeoutMs: 30_000 }).catch(
          (caught: unknown) => caught,
        );
        expect(error).toBeInstanceOf(ProtectedFailureError);
        const failure = error as ProtectedFailureError;
        expect(failure.errorKind).toBe("application");
        expect(failure.reason["message"]).toBe(sentinel);

        const original = (await client.getCompensation(runId)).record.originalFailure;
        const decoded = await protectedCodec.decodeAsync(original.value, {
          promiseId: runId,
          field: "value",
          outcome: "rejected",
        }) as { message: string };
        expect(decoded.message).toBe(sentinel);
        await expect(protectedCodec.decodeAsync(original.value, {
          promiseId: original.childId!,
          field: "value",
          outcome: "rejected",
        })).rejects.toBeInstanceOf(AuthenticationFailed);
      } finally {
        await worker.stop({ timeoutMs: 500 });
        await client.close();
      }
    });
  }, 120_000);

  it("protects workflows, child failures, signals, and key rotation", async (context) => {
    await withLiveEngine(context, async (engine) => {
      const group = `payload-protection-${randomUUID()}`;
      const origin = group;
      const parkGroup = `${group}-park`;
      const parkOrigin = parkGroup;
      const parkNewOnly = protection(parkOrigin, "new", {
        new: { encryptionKey: key(3), fingerprintKey: key(4) },
      });
      const parkUnion = protection(parkOrigin, "new", {
        old: { encryptionKey: key(1), fingerprintKey: key(2), readOnly: true },
        new: { encryptionKey: key(3), fingerprintKey: key(4) },
      });
      const union = protection(origin, "new", {
        old: { encryptionKey: key(1), fingerprintKey: key(2), readOnly: true },
        new: { encryptionKey: key(3), fingerprintKey: key(4) },
      });
      const unionCodec = new ProtectedCodec(origin, union);
      const workers: Worker[] = [];

      const client = await Client.connect({
        natsUrl: engine.natsUrl,
        httpUrl: engine.httpUrl,
        group,
        origin,
        payloadProtection: union,
      });
      const parkingClient = await Client.connect({
        natsUrl: engine.natsUrl,
        httpUrl: engine.httpUrl,
        group: parkGroup,
        origin: parkOrigin,
        payloadProtection: protection(parkOrigin, "old", {
          old: { encryptionKey: key(1), fingerprintKey: key(2) },
        }),
      });
      const parkingUnionClient = await Client.connect({
        natsUrl: engine.natsUrl,
        httpUrl: engine.httpUrl,
        group: parkGroup,
        origin: parkOrigin,
        payloadProtection: parkUnion,
      });

      const sentinel = `LIVE-SENTINEL-${randomUUID()}`;
      const childFailure = `CHILD-FAILURE-${randomUUID()}`;
      const childFn = () => {
        throw new Error(childFailure);
      };
      const workflow = function* (ctx: Context, value: unknown) {
        try {
          yield* ctx.step(childFn);
        } catch {
          return { childFailure, value };
        }
        return { value };
      };

      const worker = await Worker.connect({
        url: engine.natsUrl,
        group,
        pid: "protected-worker",
        origin,
        ttl: 1_000,
        payloadProtection: union,
      });
      worker.register("childFn", childFn, { retry: new Never() });
      worker.register("workflow", workflow, { retry: new Never() });
      await worker.start();
      workers.push(worker);

      try {
        const runId = `protected-${randomUUID()}`;
        const handle = await client.workflows.start(runId, "workflow", [sentinel]);
        await expect(handle.result({ timeoutMs: 30_000 })).resolves.toEqual({
          childFailure,
          value: sentinel,
        });

        const child = await client.promises.get(`${runId}.0`);
        await expect(unionCodec.decodeAsync(child.value, {
          promiseId: `${runId}.0`,
          field: "value",
          outcome: "rejected",
        })).resolves.toEqual({ name: "Error", message: childFailure });

        const inbox = `inbox-${randomUUID()}`;
        const identity = {
          inbox,
          signal: "approval",
          messageId: "m-1",
          payload: { secret: sentinel },
        };
        const first = await client.signals.send(identity);
        const duplicate = await client.signals.send(identity);
        expect(first.duplicate).toBe(false);
        expect(duplicate.duplicate).toBe(true);
        expect(duplicate.receipt.sequence).toBe(first.receipt.sequence);

        const parkedRun = `parked-${randomUUID()}`;
        const parkedWorker = await Worker.connect({
          url: engine.natsUrl,
          group: parkGroup,
          pid: "missing-key-worker",
          origin: parkOrigin,
          ttl: 1_000,
          payloadProtection: parkNewOnly,
        });
        const echo = (_ctx: Context, value: unknown) => value;
        parkedWorker.register("echo", echo, { retry: new Never() });
        await parkedWorker.start();
        workers.push(parkedWorker);
        await parkingClient.workflows.start(parkedRun, "echo", [sentinel]);

        await vi.waitFor(() => {
          expect(parkedWorker.parkedTaskReason(parkedRun)).toBe("key_not_found");
        }, { timeout: 30_000, interval: 100 });
        await parkedWorker.stop({ timeoutMs: 500 });
        workers.splice(workers.indexOf(parkedWorker), 1);

        const replacement = await Worker.connect({
          url: engine.natsUrl,
          group: parkGroup,
          pid: "read-only-key-worker",
          origin: parkOrigin,
          ttl: 1_000,
          payloadProtection: parkUnion,
        });
        replacement.register("echo", echo, { retry: new Never() });
        await replacement.start();
        workers.push(replacement);

        await vi.waitFor(async () => {
          const stored = await parkingUnionClient.promises.get(parkedRun);
          expect(stored.state).toBe("resolved");
          const parkCodec = new ProtectedCodec(parkOrigin, parkUnion);
          await expect(parkCodec.decodeAsync(stored.value, {
            promiseId: parkedRun,
            field: "value",
            outcome: "resolved",
          })).resolves.toBe(sentinel);
        }, { timeout: 30_000, interval: 100 });

        const raw = await NatsNetwork.connect({ url: engine.natsUrl }, origin);
        try {
          const snapshot = await raw.send<Record<string, never>, unknown>({
            kind: "debug.snap",
            head: { corrId: "", version: VERSION },
            data: {},
          });
          const rendered = JSON.stringify(snapshot.data);
          expect(rendered).not.toContain(sentinel);
          expect(rendered).not.toContain(childFailure);
          expect(rendered).not.toContain(base64UrlEncode(encoder.encode(sentinel)));
          expect(rendered).not.toContain(Buffer.from(sentinel).toString("base64"));
        } finally {
          await raw.close();
        }
      } finally {
        for (const current of workers.splice(0)) {
          await current.stop({ timeoutMs: 500 });
        }
        await parkingClient.close();
        await parkingUnionClient.close();
        await client.close();
      }
    }, { extraArgs: ["--debug"] });
  }, 120_000);
});
