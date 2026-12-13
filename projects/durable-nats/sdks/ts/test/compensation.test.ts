import { describe, expect, it } from "vitest";
import {
  CompensationActionUnknownError,
  CompensationClosedError,
  CompensationLeaseHolderMismatchError,
  CompensationOpenError,
  CompensationNamespace,
  CompensationPlan,
  Context,
  EngineIncompatibleError,
  FunctionRegistry,
  LocalNetwork,
  NetworkError,
  PromiseNamespace,
  compensationActionId,
  compensationChildId,
  defaultCodec,
  requireCompensationCapability,
  runCoroutine,
  type CompensationRunResult,
  type Network,
  type NetworkForCompensation,
} from "../src/index.js";

const RUN_TIMEOUT = 60_000;

function targetTags(runId: string): Record<string, string> {
  return {
    "workflow:fn": "workflow",
    "workflow:target": "workers.test",
    "workflow:branch": runId,
  };
}

function networkRecording(sent: string[]): Network {
  return {
    send: async (env) => {
      sent.push(env.kind);
      throw new Error("unexpected network request");
    },
    subscribe: async () => () => undefined,
    publish: async () => undefined,
    close: async () => undefined,
  };
}

async function createRun(
  network: LocalNetwork,
  runId: string,
): Promise<void> {
  await network.send({
    kind: "promise.create",
    head: { corrId: "", version: "" },
    data: {
      id: runId,
      timeoutAt: Date.now() + RUN_TIMEOUT,
      param: {},
      tags: targetTags(runId),
    },
  });
}

async function runWorkflow(
  network: LocalNetwork,
  runId: string,
  workflow: (ctx: Context) => Generator<any, unknown, unknown>,
): Promise<Awaited<ReturnType<typeof runCoroutine>>> {
  const ctx = new Context({
    corrId: runId,
    network,
    codec: defaultCodec,
    pid: "test-worker",
    ttl: 30_000,
    group: "test",
    registry: new FunctionRegistry(),
  });
  return runCoroutine(runId, workflow(ctx), {
    network,
    codec: defaultCodec,
    pid: "test-worker",
    ttl: 30_000,
    group: "test",
    registry: new FunctionRegistry(),
  });
}

function reserveSeat(_ctx: Context, seat: string): string {
  return seat;
}

function chargeCard(_ctx: Context, shouldFail: boolean): string {
  if (shouldFail) throw new Error("billing failed");
  return "receipt";
}

describe("compensation identity", () => {
  it("derives stable action and reserved child ids without attempt identity", () => {
    const first = compensationActionId("run-1", "run-1.0", "release");
    const replay = compensationActionId("run-1", "run-1.0", "release");

    expect(first).toBe(replay);
    expect(compensationActionId("run-1", "run-1.0", "refund")).not.toBe(first);
    expect(compensationActionId("run-1", "run-1.1", "release")).not.toBe(first);
    expect(compensationActionId("run-2", "run-1.0", "release")).not.toBe(first);
    expect(compensationChildId("run-1", first)).toBe(
      compensationChildId("run-1", first),
    );
    expect(compensationChildId("run-1", first)).toMatch(
      /^run-1\/compensation\/[0-9a-f]{64}$/,
    );
  });

  it("keeps parallel groups in declaration order in the plan", () => {
    const plan = CompensationPlan.empty()
      .add({
        actionKey: "refund",
        targetChildId: "run-1.0",
        run: () => undefined,
      })
      .parallel("cleanup", [
        { actionKey: "release", targetChildId: "run-1.1", run: () => undefined },
        { actionKey: "notify", targetChildId: "run-1.2", run: () => undefined },
      ]);

    const resolved = plan.resolve("run-1");
    expect(resolved.map((action) => action.actionKey)).toEqual([
      "refund",
      "release",
      "notify",
    ]);
    expect(resolved.map((action) => action.group)).toEqual([
      undefined,
      "cleanup",
      "cleanup",
    ]);
    expect(new Set(resolved.map((action) => action.actionId)).size).toBe(3);
  });
});

describe("compensation capability", () => {
  it("fails before an action when the capability is absent", async () => {
    const network: Network = {
      send: async () => {
        throw new Error("not used");
      },
      subscribe: async () => () => undefined,
      publish: async () => undefined,
      close: async () => undefined,
    };
    Object.assign(network, { capabilities: { compensation: false } });
    await expect(
      requireCompensationCapability({ network }),
    ).rejects.toBeInstanceOf(EngineIncompatibleError);
  });

  it("accepts an engine that advertises the capability", async () => {
    const network: Network = {
      send: async () => {
        throw new Error("not used");
      },
      subscribe: async () => () => undefined,
      publish: async () => undefined,
      close: async () => undefined,
    };
    Object.assign(network, { capabilities: { compensation: true } });
    await expect(
      requireCompensationCapability({ network }),
    ).resolves.toBeUndefined();
  });
});

describe("compensation execution", () => {
  it("refuses an empty plan in ctx.compensate before any network request", () => {
    const sent: string[] = [];
    const ctx = new Context({
      corrId: "run-empty-ctx",
      network: networkRecording(sent),
      codec: defaultCodec,
      pid: "test-worker",
      ttl: 30_000,
      group: "test",
      registry: new FunctionRegistry(),
    });
    const attempt = () =>
      ctx
        .compensate(CompensationPlan.empty(), { failure: new Error("boom") })
        .next();

    expect(attempt).toThrow(TypeError);
    expect(attempt).toThrow(
      "ctx.compensate() requires at least one action; with nothing to undo, raise the original failure instead",
    );
    expect(sent).toEqual([]);
  });

  it("refuses an empty plan in compensation begin before any network request", async () => {
    const sent: string[] = [];
    const network: NetworkForCompensation = {
      send: async (env) => {
        sent.push(env.kind);
        throw new Error("unexpected network request");
      },
    };
    const compensations = new CompensationNamespace(network);

    const error = await compensations
      .begin("run-empty-begin", {
        pid: "worker-a",
        version: 1,
        originalFailure: { value: {} },
        actions: [],
      })
      .then(
        () => undefined,
        (caught: unknown) => caught,
      );

    expect(error).toBeInstanceOf(TypeError);
    expect((error as Error).message).toBe(
      "compensation begin requires at least one action; with nothing to undo, raise the original failure instead",
    );
    expect(sent).toEqual([]);
  });

  it("uses reverse declaration order by default", async () => {
    const network = new LocalNetwork();
    const runId = "compensation-order";
    await createRun(network, runId);
    const calls: string[] = [];
    const plan = CompensationPlan.empty()
      .add({
        actionKey: "first",
        targetChildId: `${runId}.0`,
        run: () => {
          calls.push("first");
        },
      })
      .add({
        actionKey: "second",
        targetChildId: `${runId}.0`,
        run: () => {
          calls.push("second");
        },
      });

    const result = await runWorkflow(network, runId, function* (ctx: Context) {
      yield* ctx.step(reserveSeat, "12A");
      const chargeChild = ctx.nextChildId();
      try {
        yield* ctx.step(chargeCard, true);
      } catch (failure) {
        return yield* ctx.compensate(plan, {
          failure,
          failureChildId: chargeChild,
        });
      }
      return undefined;
    });
    expect(result.type).toBe("done");
    if (result.type !== "done") throw new Error("expected completion");
    const compensation = result.value as CompensationRunResult;
    expect(compensation.record.actions.map((action) => action.order)).toEqual([
      1,
      0,
    ]);
    expect(calls).toEqual(["second", "first"]);
  });

  it("runs an explicit parallel group concurrently", async () => {
    const network = new LocalNetwork();
    const runId = "compensation-parallel";
    await createRun(network, runId);
    let active = 0;
    let maxActive = 0;
    const work = async (name: string): Promise<void> => {
      active++;
      maxActive = Math.max(maxActive, active);
      await new Promise((resolve) => setTimeout(resolve, 20));
      active--;
      calls.push(name);
    };
    const calls: string[] = [];
    const plan = CompensationPlan.empty().parallel("cleanup", [
      {
        actionKey: "release",
        targetChildId: `${runId}.0`,
        run: () => work("release"),
      },
      {
        actionKey: "notify",
        targetChildId: `${runId}.0`,
        run: () => work("notify"),
      },
    ]);

    const result = await runWorkflow(network, runId, function* (ctx: Context) {
      yield* ctx.step(reserveSeat, "12A");
      const chargeChild = ctx.nextChildId();
      try {
        yield* ctx.step(chargeCard, true);
      } catch (failure) {
        return yield* ctx.compensate(plan, {
          failure,
          failureChildId: chargeChild,
        });
      }
      return undefined;
    });
    expect(result.type).toBe("done");
    if (result.type !== "done") throw new Error("expected completion");
    expect(maxActive).toBe(2);
    expect(calls.sort()).toEqual(["notify", "release"]);
  });

  it("replays a completed action after a crash and preserves the original failure", async () => {
    class CrashNetwork extends LocalNetwork {
      private arm = false;

      override async send<D, R>(
        env: Parameters<LocalNetwork["send"]>[0],
      ): Promise<Awaited<ReturnType<LocalNetwork["send"]>>> {
        const response = await super.send(env);
        if (
          env.kind === "compensation.action_report" &&
          (env.data as { outcome?: string }).outcome === "completed"
        ) {
          this.arm = true;
        }
        if (
          this.arm &&
          env.kind === "promise.create" &&
          typeof (env.data as { id?: unknown }).id === "string" &&
          ((env.data as { id: string }).id.includes("/compensation/"))
        ) {
          throw new NetworkError("simulated crash before the next action");
        }
        return response;
      }
    }

    const network = new CrashNetwork();
    const runId = "compensation-replay";
    await createRun(network, runId);
    const calls: string[] = [];
    const planFor = (): CompensationPlan =>
      CompensationPlan.empty()
        .add({
          actionKey: "first",
          targetChildId: `${runId}.0`,
          order: 0,
          run: () => {
            calls.push("first");
          },
          evidence: "first completed",
        })
        .add({
          actionKey: "second",
          targetChildId: `${runId}.0`,
          order: 1,
          run: () => {
            calls.push("second");
          },
          evidence: "second completed",
        });

    const workflow = function* (ctx: Context): Generator<any, unknown, unknown> {
      const reserveChild = ctx.nextChildId();
      yield* ctx.step(reserveSeat, "12A");
      const chargeChild = ctx.nextChildId();
      try {
        yield* ctx.step(chargeCard, true);
      } catch (failure) {
        return yield* ctx.compensate(planFor(), {
          failure,
          failureChildId: chargeChild,
        });
      }
      expect(reserveChild).toBe(`${runId}.0`);
      return undefined;
    };

    const first = await runWorkflow(network, runId, workflow).catch(
      (error: unknown) => error,
    );
    expect(first).toBeInstanceOf(Error);
    expect(calls).toEqual(["first"]);

    const second = await runWorkflow(network, runId, workflow);
    expect(second.type).toBe("done");
    if (second.type !== "done") throw new Error("expected completion");
    expect(second.settledByCompensation).toBe(true);
    expect(calls).toEqual(["first", "second"]);

    const result = second.value as CompensationRunResult;
    expect(result.status).toBe("completed");
    expect(result.record.actions.map((action) => action.outcome)).toEqual([
      "completed",
      "completed",
    ]);
    const root = await network.send({
      kind: "promise.get",
      head: { corrId: "", version: "" },
      data: { id: runId },
    });
    expect(root.data.promise.state).toBe("rejected");
    expect(defaultCodec.decode(root.data.promise.value)).toEqual({
      message: "billing failed",
    });
  });

  it("opens an inspection intervention for a failed action", async () => {
    const network = new LocalNetwork();
    const runId = "compensation-failure";
    await createRun(network, runId);

    const workflow = function* (ctx: Context): Generator<any, unknown, unknown> {
      yield* ctx.step(reserveSeat, "12A");
      const chargeChild = ctx.nextChildId();
      try {
        yield* ctx.step(chargeCard, true);
      } catch (failure) {
        const plan = CompensationPlan.empty().add({
          actionKey: "release",
          targetChildId: `${runId}.0`,
          run: () => {
            throw new Error("provider rejected release");
          },
          evidence: "provider rejected release",
          allowedResolutions: ["mark_failed"],
        });
        return yield* ctx.compensate(plan, {
          failure,
          failureChildId: chargeChild,
        });
      }
      return undefined;
    };

    const result = await runWorkflow(network, runId, workflow);
    if (result.type === "error") throw result.error;
    expect(result.type).toBe("done");
    if (result.type !== "done") throw new Error("expected completion");
    const compensation = result.value as CompensationRunResult;
    expect(compensation.status).toBe("failed");
    expect(compensation.needsIntervention?.actionId).toBe(
      compensation.record.actions[0]?.actionId,
    );
    expect(compensation.record.outcome).toBe("compensation_failed");
    const inspection = await network.send({
      kind: "run.inspect",
      head: { corrId: "", version: "" },
      data: { id: runId },
    });
    expect(inspection.data.reason.kind).toBe("needs_intervention");

    const namespace = new CompensationNamespace(network);
    const actionId = compensation.record.actions[0]!.actionId;
    const acknowledged = await namespace.resolve(runId, {
      actionId,
      resolution: "mark_failed",
      evidence: "operator confirmed provider state",
    });
    expect(acknowledged.intervention.status).toBe("resolved");
    expect(acknowledged.resolution).toBe("mark_failed");
    const terminal = await network.send({
      kind: "run.inspect",
      head: { corrId: "", version: "" },
      data: { id: runId },
    });
    expect(terminal.data.reason.kind).toBe("terminal");
    await expect(
      namespace.resolve(runId, {
        actionId,
        resolution: "retry",
        evidence: "operator confirmed provider state",
      }),
    ).rejects.toBeInstanceOf(CompensationClosedError);
    expect(defaultCodec.decode(compensation.promise.value)).toEqual({
      message: "billing failed",
    });
  });

  it("does not treat an unknown action outcome as completion", async () => {
    const network = new LocalNetwork();
    const runId = "compensation-unknown";
    await createRun(network, runId);

    const workflow = function* (ctx: Context): Generator<any, unknown, unknown> {
      yield* ctx.step(reserveSeat, "12A");
      const chargeChild = ctx.nextChildId();
      try {
        yield* ctx.step(chargeCard, true);
      } catch (failure) {
        const plan = CompensationPlan.empty().add({
          actionKey: "release",
          targetChildId: `${runId}.0`,
          run: () => {
            throw new CompensationActionUnknownError(
              "provider timed out",
              "provider outcome could not be read",
            );
          },
        });
        return yield* ctx.compensate(plan, {
          failure,
          failureChildId: chargeChild,
        });
      }
      return undefined;
    };

    const result = await runWorkflow(network, runId, workflow);
    if (result.type === "error") throw result.error;
    expect(result.type).toBe("done");
    if (result.type !== "done") throw new Error("expected completion");
    const compensation = result.value as CompensationRunResult;
    expect(compensation.status).toBe("needs_intervention");
    expect(compensation.record.outcome).toBeUndefined();
    expect(compensation.record.actions[0]?.outcome).toBe("unknown");
    const root = await network.send({
      kind: "promise.get",
      head: { corrId: "", version: "" },
      data: { id: runId },
    });
    expect(root.data.promise.state).toBe("pending");

    const direct = await new PromiseNamespace(network, defaultCodec)
      .resolve(runId, "late")
      .catch((caught: unknown) => caught);
    expect(direct).toBeInstanceOf(CompensationOpenError);

    const namespace = new CompensationNamespace(network);
    const resolved = await namespace.resolve(runId, {
      actionId: compensation.record.actions[0]!.actionId,
      resolution: "mark_completed",
      actionOutcome: "completed",
    });
    expect(resolved.record.outcome).toBe("completed");
    expect(resolved.actionOutcome).toBe("completed");
    expect(resolved.promise.state).toBe("rejected");
  });
});

describe("compensation leases", () => {
  it("returns a typed not-found error without recursive enrichment", async () => {
    const namespace = new CompensationNamespace(new LocalNetwork());
    const error = await namespace.get("missing").catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(Error);
    expect((error as { code?: string }).code).toBe("not_found");
  });

  it("reports a plan conflict for an empty begin on a run that already has a plan", async () => {
    const network = new LocalNetwork();
    const runId = "compensation-empty-after-plan";
    await createRun(network, runId);
    const acquired = await network.send<unknown, { task: { version: number } }>({
      kind: "task.acquire",
      head: { corrId: "", version: "" },
      data: { id: runId, version: 0, pid: "worker-a", ttl: 30_000 },
    });
    const version = acquired.data.task.version;
    const actionId = compensationActionId(runId, `${runId}.0`, "release");
    await new CompensationNamespace(network).begin(runId, {
      pid: "worker-a",
      version,
      originalFailure: { value: {} },
      actions: [{ actionId, targetChildId: `${runId}.0` }],
    });

    const error = await network
      .send({
        kind: "compensation.begin",
        head: { corrId: "", version: "" },
        data: {
          id: runId,
          recordVersion: 1,
          pid: "worker-a",
          version,
          originalFailure: { value: {} },
          actions: [],
        },
      })
      .catch((caught: unknown) => caught);
    const response = (error as {
      status?: number;
      response?: { data?: { code?: string; compensation?: { actions?: unknown[] } } };
    });
    expect(response.status).toBe(409);
    expect(response.response?.data?.code).toBe("compensation_plan_conflict");
    expect(response.response?.data?.compensation?.actions).toHaveLength(1);
  });

  it("rejects a stale lease holder", async () => {
    const network = new LocalNetwork();
    const runId = "compensation-lease";
    await createRun(network, runId);
    const acquired = await network.send<unknown, { task: { version: number } }>({
      kind: "task.acquire",
      head: { corrId: "", version: "" },
      data: { id: runId, version: 0, pid: "worker-a", ttl: 30_000 },
    });
    const version = acquired.data.task.version;
    const namespace = new CompensationNamespace(network);
    const actionId = compensationActionId(runId, `${runId}.0`, "release");
    await namespace.begin(runId, {
      pid: "worker-a",
      version,
      originalFailure: { value: {} },
      actions: [{ actionId, targetChildId: `${runId}.0` }],
    });
    await network.send({
      kind: "task.release",
      head: { corrId: "", version: "" },
      data: { id: runId, version },
    });
    await network.send({
      kind: "task.acquire",
      head: { corrId: "", version: "" },
      data: { id: runId, version, pid: "worker-b", ttl: 30_000 },
    });

    const error = await namespace
      .reportAction(runId, {
        pid: "worker-a",
        version,
        actionId,
        outcome: "completed",
      })
      .catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(CompensationLeaseHolderMismatchError);
  });
});
