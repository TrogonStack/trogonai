/**
 * Live acceptance for durable run cancellation.
 *
 * Enable with DURABLE_NATS_E2E=1 and
 * DURABLE_NATS_E2E_BINARY=/absolute/path/to/durable-nats.
 */

import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { randomUUID } from "node:crypto";
import {
  CancelIdConflictError,
  CancellationNamespace,
  Client,
  NatsNetwork,
  ParentCanceledError,
  PromiseNamespace,
  ReconcileConflictError,
  RunCanceledError,
  Worker,
  defaultCodec,
  workerSubject,
  type Context,
} from "../src/index.js";
import { sleep } from "./helpers/e2e.js";
import { createLiveRun, type LiveEngine } from "./helpers/liveHarness.ts";

const E2E = process.env["DURABLE_NATS_E2E"] === "1";
const ORIGIN = "cancel-e2e-origin";

describe.skipIf(!E2E)("durable run cancellation e2e", () => {
  const live = createLiveRun();
  let engine: LiveEngine;
  let nats: NatsNetwork;
  let cancellations: CancellationNamespace;
  let promises: PromiseNamespace;
  let httpClient: Client;
  const workers: Worker[] = [];

  beforeAll(async () => {
    const started = await live.start();
    if (!started) return;
    engine = started;
    nats = await NatsNetwork.connect({ url: engine.natsUrl }, ORIGIN);
    cancellations = new CancellationNamespace(nats);
    promises = new PromiseNamespace(nats, defaultCodec);
    httpClient = await Client.connect({
      natsUrl: "nats://127.0.0.1:1",
      httpUrl: engine.httpUrl,
      group: "cancel-e2e-http",
      origin: ORIGIN,
    });
  }, 120_000);

  afterAll(async () => {
    for (const worker of workers.splice(0)) {
      await worker.stop();
    }
    await nats?.close();
    await httpClient?.close();
    await live.close();
  }, 120_000);

  beforeEach((context) => live.skipIfUnavailable(context));

  function id(prefix: string): string {
    return `${prefix}-${randomUUID()}`;
  }

  async function startRun(
    runId: string,
    fnName: string,
    group: string,
    args: unknown[] = [],
  ): Promise<void> {
    await promises.create(runId, {
      timeoutAt: Date.now() + 120_000,
      param: defaultCodec.encode(args),
      tags: {
        "workflow:fn": fnName,
        "workflow:target": `nats://${workerSubject(group)}`,
        "workflow:branch": runId,
      },
    });
  }

  async function startWorker(
    group: string,
    pid: string,
    register: (worker: Worker) => void,
    opts: { ttl?: number; cleanupTimeoutMs?: number } = {},
  ): Promise<Worker> {
    const worker = await Worker.connect({
      url: engine.natsUrl,
      group,
      pid,
      origin: ORIGIN,
      ttl: opts.ttl ?? 2_000,
      cleanupTimeoutMs: opts.cleanupTimeoutMs ?? 1_000,
    });
    register(worker);
    await worker.start();
    workers.push(worker);
    return worker;
  }

  async function awaitCancellation(
    runId: string,
    predicate: (record: Awaited<ReturnType<CancellationNamespace["get"]>>["cancellation"]) => boolean,
  ): Promise<Awaited<ReturnType<CancellationNamespace["get"]>>> {
    return vi.waitFor(
      async () => {
        const result = await cancellations.get(runId);
        expect(predicate(result.cancellation)).toBe(true);
        return result;
      },
      { timeout: 20_000, interval: 100 },
    );
  }

  it("cancels a never-acquired run and keeps the first intent", async () => {
    const runId = id("cancel-never");
    await promises.create(runId, { timeoutAt: Date.now() + 60_000 });

    const first = await cancellations.cancel(runId, {
      code: "user",
      detail: "stop",
      requester: "alice",
      cancelId: "cancel-1",
    });
    expect(first.created).toBe(true);
    expect(first.cancellation.winner).toBe("canceled");
    expect(first.cancellation.stage).toBe("accepted");
    expect(first.cancellation.effect.certainty).toBe("none");
    expect(first.promise.state).toBe("rejected_canceled");

    const retry = await cancellations.cancel(runId, {
      code: "user",
      detail: "stop",
      requester: "alice",
      cancelId: "cancel-1",
    });
    expect(retry.created).toBe(false);
    expect(retry.cancellation.cancelId).toBe("cancel-1");

    const conflict = await cancellations
      .cancel(runId, {
        code: "other",
        detail: "different",
        cancelId: "cancel-1",
      })
      .catch((error: unknown) => error);
    expect(conflict).toBeInstanceOf(CancelIdConflictError);
    expect((conflict as CancelIdConflictError).record?.reason.code).toBe("user");

    const differentId = await cancellations.cancel(runId, {
      code: "later",
      cancelId: "cancel-2",
    });
    expect(differentId.created).toBe(false);
    expect(differentId.cancellation.cancelId).toBe("cancel-1");
  }, 30_000);

  it("keeps the completed outcome when completion wins", async () => {
    const runId = id("cancel-completed");
    await promises.create(runId, { timeoutAt: Date.now() + 60_000 });
    await promises.resolve(runId, "done");

    const result = await cancellations.cancel(runId, {
      code: "late",
      cancelId: "late-cancel",
    });
    expect(result.cancellation.winner).toBe("completed_before_cancel");
    expect(result.cancellation.rootState).toBe("resolved");
    expect(result.promise.state).toBe("resolved");
  }, 30_000);

  it("observes a running handler, stops its next durable call, and acknowledges cleanup", async () => {
    const group = `cancel-loop-${randomUUID()}`;
    const runId = id("cancel-running");
    const ledger: number[] = [];
    let hookRuns = 0;
    let ledgerAtObservation: number | undefined;
    let observedError: unknown;
    let observedContext: Context | undefined;
    let markChildStarted: (() => void) | undefined;
    const childStarted = new Promise<void>((resolve) => {
      markChildStarted = resolve;
    });

    await startWorker(group, "loop-worker", (worker) => {
      worker.register("looper", function* (ctx: Context) {
        ctx.onCancellation(() => {
          hookRuns++;
          ledgerAtObservation = ledger.length;
          return {
            certainty: "completed" as const,
            evidence: "effect ledger drained",
          };
        });
        try {
          while (true) {
            yield* ctx.step(async () => {
              ledger.push(Date.now());
              markChildStarted?.();
              await sleep(1_500);
              return ledger.length;
            });
            if (ctx.cancelled) break;
          }
          yield* ctx.step(() => "unreachable");
          return "done";
        } catch (error) {
          observedError = error;
          observedContext = ctx;
          throw error;
        }
      });
    });

    await startRun(runId, "looper", group);
    await childStarted;
    await cancellations.cancel(runId, { code: "stop", cancelId: "loop-cancel" });

    const result = await awaitCancellation(
      runId,
      (record) => record.stage === "acknowledged",
    );
    expect(result.cancellation.winner).toBe("canceled");
    expect(result.cancellation.worker?.cleanup.outcome).toBe("completed");
    expect(result.cancellation.worker?.effect).toEqual({
      certainty: "completed",
      evidence: "effect ledger drained",
    });
    expect(hookRuns).toBe(1);
    await vi.waitFor(() => expect(observedError).toBeInstanceOf(RunCanceledError), {
      timeout: 5_000,
      interval: 10,
    });
    expect(observedError).toBeInstanceOf(RunCanceledError);
    expect(observedContext?.cancelled).toBe(true);
    expect(observedContext?.signal.aborted).toBe(true);
    expect(ledgerAtObservation).toBeDefined();
    await vi.waitFor(() => expect(ledger.length).toBe(ledgerAtObservation), {
      timeout: 5_000,
      interval: 10,
    });
    expect(ledger.length).toBe(ledgerAtObservation);
  }, 45_000);

  it("records completed, failed, timed_out, and skipped cleanup outcomes", async () => {
    const group = `cancel-cleanup-${randomUUID()}`;
    const started: Record<string, () => void> = {};
    const waits = new Map<string, Promise<void>>();
    for (const name of ["thrower", "slowhook", "nohook"]) {
      waits.set(
        name,
        new Promise<void>((resolve) => {
          started[name] = resolve;
        }),
      );
    }

    await startWorker(
      group,
      "cleanup-worker",
      (worker) => {
        worker.register("thrower", async (ctx: Context) => {
          ctx.onCancellation(() => {
            throw new Error("cleanup exploded");
          });
          started["thrower"]!();
          await sleep(3_000);
          return "done";
        });
        worker.register("slowhook", async (ctx: Context) => {
          ctx.onCancellation(async () => {
            await sleep(500);
            return { certainty: "completed" as const, evidence: "late" };
          });
          started["slowhook"]!();
          await sleep(3_000);
          return "done";
        });
        worker.register("nohook", async () => {
          started["nohook"]!();
          await sleep(3_000);
          return "done";
        });
      },
      { cleanupTimeoutMs: 100 },
    );

    for (const name of ["thrower", "slowhook", "nohook"]) {
      const runId = id(`cancel-${name}`);
      await startRun(runId, name, group);
      await waits.get(name);
      await cancellations.cancel(runId, { code: "stop", cancelId: `${name}-c` });
      const result = await awaitCancellation(
        runId,
        (record) => record.stage === "acknowledged",
      );
      const expected =
        name === "thrower"
          ? "failed"
          : name === "slowhook"
            ? "timed_out"
            : "skipped";
      expect(result.cancellation.worker?.cleanup.outcome).toBe(expected);
      expect(result.promise.state).toBe("rejected_canceled");
      if (name === "nohook") {
        expect(result.cancellation.effect.certainty).toBe("unknown");
        expect(result.cancellation.effect.evidence).toContain(
          "could not determine",
        );
      }
    }
  }, 60_000);

  it("propagates to normal children and leaves detached children independent", async () => {
    const parentId = id("cancel-parent");
    const childId = `${parentId}.0`;
    const detachedId = `${parentId}.d0`;
    await promises.create(parentId, { timeoutAt: Date.now() + 60_000 });
    await promises.create(childId, {
      timeoutAt: Date.now() + 60_000,
      tags: {
        "workflow:parent": parentId,
        "workflow:scope": "local",
      },
    });
    await promises.create(detachedId, {
      timeoutAt: Date.now() + 60_000,
      tags: {
        "workflow:parent": parentId,
        "workflow:scope": "global",
      },
    });

    await cancellations.cancel(parentId, {
      code: "stop",
      cancelId: "tree-cancel",
    });

    const child = await promises.get(childId);
    expect(child.state).toBe("rejected_canceled");
    const childRecord = await cancellations.get(childId);
    expect(childRecord.cancellation.rootId).toBe(parentId);
    expect(childRecord.cancellation.rootCancelId).toBe("tree-cancel");
    expect(childRecord.cancellation.cancelId).toBe("tree-cancel");

    const detached = await promises.get(detachedId);
    expect(detached.state).toBe("pending");
    await promises.resolve(detachedId, "finished");
    expect((await promises.get(detachedId)).state).toBe("resolved");
  }, 30_000);

  it("fences a late normal child create with the typed parent error", async () => {
    const parentId = id("cancel-fence");
    const childId = `${parentId}.0`;
    const existingId = `${parentId}.existing`;
    await promises.create(parentId, { timeoutAt: Date.now() + 60_000 });
    await promises.create(existingId, {
      timeoutAt: Date.now() + 60_000,
      tags: {
        "workflow:parent": parentId,
        "workflow:scope": "local",
      },
    });
    await cancellations.cancel(parentId, { code: "stop", cancelId: "fence-c" });

    const retained = await promises.create(existingId, {
      timeoutAt: Date.now() + 60_000,
      tags: {
        "workflow:parent": parentId,
        "workflow:scope": "local",
      },
    });
    expect(retained.id).toBe(existingId);

    const error = await promises
      .create(childId, {
        timeoutAt: Date.now() + 60_000,
        tags: {
          "workflow:parent": parentId,
          "workflow:scope": "local",
        },
      })
      .catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(ParentCanceledError);
    expect((error as ParentCanceledError).parentId).toBe(parentId);

    const missing = await promises.get(childId).catch((caught: unknown) => caught);
    expect(missing).toBeInstanceOf(Error);
    expect((missing as Error).message).toContain("404");
  }, 30_000);

  it("discovers a cancellation through cancel.get when the lease is already gone", async () => {
    const group = `cancel-late-${randomUUID()}`;
    const runId = id("cancel-late");
    let signalStarted: (() => void) | undefined;
    const started = new Promise<void>((resolve) => {
      signalStarted = resolve;
    });

    await startWorker(
      group,
      "late-worker",
      (worker) => {
        worker.register("finisher", async () => {
          signalStarted?.();
          await sleep(1_000);
          return "done";
        });
      },
      { ttl: 30_000 },
    );

    await startRun(runId, "finisher", group);
    await started;
    await cancellations.cancel(runId, { code: "stop", cancelId: "late-c" });

    const result = await awaitCancellation(
      runId,
      (record) => record.stage === "acknowledged",
    );
    expect(result.cancellation.worker?.cleanup.outcome).toBe("skipped");
    expect(result.cancellation.worker?.pid).toBe("late-worker");
  }, 30_000);

  it("reconciles each outcome and keeps the first reconciliation", async () => {
    for (const [outcome, certainty] of [
      ["no_effect", "none"],
      ["effect_kept", "completed"],
      ["effect_reverted", "completed"],
    ] as const) {
      const runId = id(`cancel-reconcile-${outcome}`);
      await promises.create(runId, { timeoutAt: Date.now() + 60_000 });
      await cancellations.cancel(runId, { code: "stop", cancelId: "r-c" });
      const result = await cancellations.reconcile(runId, {
        outcome,
        evidence: `provider evidence for ${outcome}`,
      });
      expect(result.cancellation.stage).toBe("reconciled");
      expect(result.cancellation.effect.certainty).toBe(certainty);
      expect(result.cancellation.reconciliation?.outcome).toBe(outcome);

      const conflict = await cancellations
        .reconcile(runId, { outcome: "no_effect", evidence: "different" })
        .catch((error: unknown) => error);
      if (outcome === "no_effect") {
        expect(conflict).toBeInstanceOf(ReconcileConflictError);
        expect(
          (conflict as ReconcileConflictError).record?.reconciliation?.outcome,
        ).toBe("no_effect");
      } else {
        expect(conflict).toBeInstanceOf(ReconcileConflictError);
      }
    }
  }, 45_000);

  it("runs the never-acquired and reconcile flows over Connect", async () => {
    const runId = id("cancel-connect-never");
    await httpClient.promises.create(runId, {
      timeoutAt: Date.now() + 60_000,
    });
    const first = await httpClient.cancellations.cancel(runId, {
      code: "user",
      detail: "stop",
      cancelId: "connect-c",
    });
    expect(first.created).toBe(true);
    expect(first.cancellation.winner).toBe("canceled");
    expect(first.promise.state).toBe("rejected_canceled");

    const retry = await httpClient.cancellations.cancel(runId, {
      code: "user",
      detail: "stop",
      cancelId: "connect-c",
    });
    expect(retry.created).toBe(false);

    const conflict = await httpClient.cancellations
      .cancel(runId, {
        code: "other",
        detail: "different",
        cancelId: "connect-c",
      })
      .catch((error: unknown) => error);
    expect(conflict).toBeInstanceOf(CancelIdConflictError);
    expect((conflict as CancelIdConflictError).record?.reason.code).toBe("user");

    const reconcileId = id("cancel-connect-reconcile");
    await httpClient.promises.create(reconcileId, {
      timeoutAt: Date.now() + 60_000,
    });
    await httpClient.cancellations.cancel(reconcileId, {
      code: "stop",
      cancelId: "connect-r",
    });
    const reconciled = await httpClient.cancellations.reconcile(reconcileId, {
      outcome: "effect_kept",
      evidence: "provider charge remains",
    });
    expect(reconciled.cancellation.stage).toBe("reconciled");
    expect(reconciled.cancellation.effect.certainty).toBe("completed");

    const reconcileConflict = await httpClient.cancellations
      .reconcile(reconcileId, { outcome: "no_effect", evidence: "different" })
      .catch((error: unknown) => error);
    expect(reconcileConflict).toBeInstanceOf(ReconcileConflictError);
    expect(
      (reconcileConflict as ReconcileConflictError).record?.reconciliation
        ?.outcome,
    ).toBe("effect_kept");
  }, 45_000);
});
