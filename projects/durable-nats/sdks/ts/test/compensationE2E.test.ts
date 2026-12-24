/**
 * Live booking compensation acceptance.
 *
 * Enable with DURABLE_NATS_E2E=1 and
 * DURABLE_NATS_E2E_BINARY=/path/to/durable-nats.
 */

import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { randomUUID } from "node:crypto";
import {
  CompensationPlan,
  CompensationNamespace,
  Never,
  NatsNetwork,
  PromiseNamespace,
  RUN_COMPENSATION_CAPABILITY,
  Worker,
  defaultCodec,
  workerSubject,
  type Context,
} from "../src/index.js";
import { sleep } from "./helpers/e2e.js";
import { createLiveRun, type LiveEngine } from "./helpers/liveHarness.ts";

const E2E = process.env["DURABLE_NATS_E2E"] === "1";
const ORIGIN = "compensation-e2e-origin";

describe.skipIf(!E2E)("durable run compensation e2e", () => {
  const live = createLiveRun();
  let engine: LiveEngine;
  let nats: NatsNetwork;
  let promises: PromiseNamespace;
  let compensations: CompensationNamespace;
  const workers: Worker[] = [];

  beforeAll(async () => {
    const started = await live.start();
    if (!started) return;
    engine = started;
    nats = await NatsNetwork.connect({ url: engine.natsUrl }, ORIGIN);
    promises = new PromiseNamespace(nats, defaultCodec);
    compensations = new CompensationNamespace(nats);
  }, 120_000);

  afterAll(async () => {
    for (const worker of workers.splice(0)) {
      await worker.stop({ timeoutMs: 500 });
    }
    await nats?.close();
    await live.close();
  }, 120_000);

  beforeEach((context) => live.skipIfUnavailable(context));

  function id(prefix: string): string {
    return `${prefix}-${randomUUID()}`;
  }

  it("releases the reservation once and keeps the original billing failure", async () => {
    const group = `compensation-${randomUUID()}`;
    const runId = id("booking");
    const provider = {
      reserveInvocations: 0,
      chargeInvocations: 0,
      releaseInvocations: 0,
      auditInvocations: 0,
      successfulAudits: 0,
    };
    let auditAttempt = 0;
    let markAuditStarted: (() => void) | undefined;
    const auditStarted = new Promise<void>((resolve) => {
      markAuditStarted = resolve;
    });
    let releaseCrashGate: (() => void) | undefined;
    const crashGate = new Promise<void>((resolve) => {
      releaseCrashGate = resolve;
    });

    async function reserveSeat(_ctx: Context, request: unknown): Promise<string> {
      provider.reserveInvocations++;
      const { seat } = request as { seat: string };
      return seat;
    }

    async function chargeCard(_ctx: Context): Promise<string> {
      provider.chargeInvocations++;
      throw new Error("billing failed");
    }

    async function releaseSeat(_ctx: Context): Promise<void> {
      provider.releaseInvocations++;
    }

    async function auditRelease(_ctx: Context): Promise<void> {
      auditAttempt++;
      if (auditAttempt === 1) {
        markAuditStarted?.();
        await crashGate;
        throw new Error("simulated worker crash");
      }
      provider.auditInvocations++;
      provider.successfulAudits++;
    }

    function* booking(ctx: Context): Generator<any, unknown, unknown> {
      const reserveChildId = ctx.nextChildId();
      const seat = yield* ctx.step<string>(reserveSeat, { seat: "12A" });
      const chargeChildId = ctx.nextChildId();
      try {
        yield* ctx.step<string>(chargeCard, { card: "4000" });
        return { status: "booked", seat };
      } catch (failure) {
        const plan = CompensationPlan.empty()
          .add({
            actionKey: "release",
            targetChildId: reserveChildId,
            run: releaseSeat,
            order: 0,
            evidence: "reservation released",
          })
          .add({
            actionKey: "audit",
            targetChildId: reserveChildId,
            run: auditRelease,
            order: 1,
            evidence: "release audited",
          });
        return yield* ctx.compensate(plan, {
          failure,
          failureChildId: chargeChildId,
        });
      }
    }

    function register(worker: Worker): void {
      worker.register("reserveSeat", reserveSeat, { retry: new Never() });
      worker.register("chargeCard", chargeCard, {
        idempotent: false,
        retry: new Never(),
      });
      worker.register("releaseSeat", releaseSeat, { retry: new Never() });
      worker.register("auditRelease", auditRelease, { retry: new Never() });
      worker.register("booking", booking, { retry: new Never() });
    }

    const workerA = await Worker.connect({
      url: engine.natsUrl,
      group,
      pid: "worker-a",
      origin: ORIGIN,
      ttl: 1_000,
      requiredCapabilities: [RUN_COMPENSATION_CAPABILITY],
    });
    register(workerA);
    await workerA.start();
    workers.push(workerA);

    await promises.create(runId, {
      timeoutAt: Date.now() + 120_000,
      param: defaultCodec.encode([{ card: "4000" }]),
      tags: {
        "workflow:fn": "booking",
        "workflow:target": `nats://${workerSubject(group)}`,
        "workflow:branch": runId,
      },
    });

    await vi.waitFor(() => expect(auditAttempt).toBe(1), {
      timeout: 20_000,
      interval: 50,
    });
    await auditStarted;
    const stopped = await workerA.stop({ timeoutMs: 100 });
    expect(stopped).toMatchObject({ outcome: "deadline" });
    workers.splice(workers.indexOf(workerA), 1);

    const workerB = await Worker.connect({
      url: engine.natsUrl,
      group,
      pid: "worker-b",
      origin: ORIGIN,
      ttl: 1_000,
      requiredCapabilities: [RUN_COMPENSATION_CAPABILITY],
    });
    register(workerB);
    await workerB.start();
    workers.push(workerB);
    releaseCrashGate?.();

    const result = await vi.waitFor(
      async () => {
        const current = await compensations.get(runId);
        expect(current.record.outcome).toBe("completed");
        return current;
      },
      { timeout: 30_000, interval: 100 },
    );
    expect(result.record.actions.map((action) => action.outcome)).toEqual([
      "completed",
      "completed",
    ]);
    expect(provider.reserveInvocations).toBe(1);
    expect(provider.chargeInvocations).toBe(1);
    expect(provider.releaseInvocations).toBe(1);
    expect(provider.successfulAudits).toBe(1);

    const root = await promises.get(runId);
    expect(root.state).toBe("rejected");
    expect(defaultCodec.decode(root.value)).toEqual({
      message: "billing failed",
    });
  }, 90_000);
});
