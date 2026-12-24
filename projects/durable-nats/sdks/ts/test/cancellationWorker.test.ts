import { describe, expect, it, vi } from "vitest";
import {
  AckConflictError,
  CleanupHookAlreadyRegisteredError,
  Context,
  FunctionRegistry,
  LeaseLostError,
  NetworkError,
  ParentCanceledError,
  RunCanceledError,
  RunCancellation,
  Worker,
  defaultCodec,
  runCoroutine,
  type CancellationNotice,
  type CancellationRecord,
  type CleanupHook,
  type Network,
  type RequestEnvelope,
  type ResponseEnvelope,
} from "../src/index.js";
import { sendCancellationAck } from "../src/cancellation.js";
import { getCancellationForLease } from "../src/cancellation.js";
import { VERSION } from "../src/wire.js";

class StubNetwork implements Network {
  readonly requests: RequestEnvelope<unknown>[] = [];

  constructor(
    private readonly handler: (
      env: RequestEnvelope<unknown>,
    ) => Promise<ResponseEnvelope<unknown>> = async (env) => ({
      kind: env.kind,
      head: { corrId: "", status: 200, version: VERSION },
      data: {},
    }),
  ) {}

  async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    this.requests.push(env as RequestEnvelope<unknown>);
    return (await this.handler(
      env as RequestEnvelope<unknown>,
    )) as ResponseEnvelope<R>;
  }

  subscribe(): Promise<() => void> {
    return Promise.resolve(() => undefined);
  }

  publish(): Promise<void> {
    return Promise.resolve();
  }

  close(): Promise<void> {
    return Promise.resolve();
  }
}

const notice: CancellationNotice = {
  id: "run-1",
  cancelId: "cancel-1",
  stage: "worker_observed",
  reason: {
    version: 1,
    code: "stop",
    detail: "",
    requesterAuthenticated: false,
    requestedAt: 1,
  },
  lease: { pid: "worker-a", version: 1 },
  effect: { certainty: "none" },
  acceptedAt: 1,
  workerObservedAt: 2,
};

function cancellationRecord(
  overrides: Partial<CancellationRecord> = {},
): CancellationRecord {
  return {
    id: "run-1",
    cancelId: "cancel-1",
    rootId: "run-1",
    rootCancelId: "cancel-1",
    stage: "accepted",
    winner: "canceled",
    reason: notice.reason,
    lease: { pid: "worker-a", version: 1 },
    effect: { certainty: "none" },
    children: [],
    detached: [],
    childrenTruncated: false,
    detachedTruncated: false,
    acceptedAt: 1,
    rootState: "rejected_canceled",
    intentDigest: "digest",
    ...overrides,
  };
}

function contextWith(
  cancellation?: RunCancellation,
  network: Network = new StubNetwork(),
): Context {
  return new Context({
    corrId: "run-1",
    network,
    codec: defaultCodec,
    pid: "worker-a",
    ttl: 1000,
    group: "group",
    registry: new FunctionRegistry(),
    parentTimeout: Date.now() + 60_000,
    cancellation,
  });
}

function firstEffect(gen: Generator<unknown, unknown, unknown>): any {
  const iteration = gen.next();
  if (iteration.done) throw new Error("expected an effect");
  return iteration.value;
}

describe("cancellation observation", () => {
  it("sets the read-only flag and aborts the signal once", () => {
    const listener = {
      onObserved: vi.fn(),
      onCleanupHookRegistered: vi.fn(),
    };
    const run = new RunCancellation("run-1", listener);
    expect(run.cancelled).toBe(false);
    expect(run.signal.aborted).toBe(false);

    expect(run.observe({ notice, lease: notice.lease })).toBe(true);
    expect(run.cancelled).toBe(true);
    expect(run.signal.aborted).toBe(true);
    expect(run.notice).toEqual(notice);
    expect(listener.onObserved).toHaveBeenCalledTimes(1);

    expect(run.observe({ notice, lease: notice.lease })).toBe(false);
    expect(listener.onObserved).toHaveBeenCalledTimes(1);
  });

  it("refuses a second cleanup hook", () => {
    const run = new RunCancellation("run-1", {
      onObserved: () => undefined,
      onCleanupHookRegistered: () => undefined,
    });
    run.registerCleanup(() => undefined);
    expect(() => run.registerCleanup(() => undefined)).toThrow(
      CleanupHookAlreadyRegisteredError,
    );

    const ctx = contextWith(run);
    expect(() => ctx.onCancellation(() => undefined)).toThrow(
      CleanupHookAlreadyRegisteredError,
    );
  });
});

describe("context cancellation", () => {
  const operations: Array<[string, (ctx: Context) => unknown]> = [
    ["step", (ctx) => ctx.step(() => undefined)],
    ["beginStep", (ctx) => ctx.beginStep(() => undefined)],
    ["rpc", (ctx) => ctx.rpc("remote")],
    ["sleep", (ctx) => ctx.sleep(1)],
    ["external", (ctx) => ctx.external("wait")],
    ["detached", (ctx) => ctx.detached("remote")],
    ["signalBind", (ctx) => ctx.signalBind("inbox", 1)],
    ["signalReceive", (ctx) => ctx.signalReceive("inbox", "signal")],
    ["race", (ctx) => ctx.race([ctx.sleep(1)])],
    ["waitFor", (ctx) => ctx.waitFor("wait", { timeoutMs: 1 })],
    ["version", (ctx) => ctx.version("change", 1)],
    ["now", (ctx) => ctx.now()],
    ["random", (ctx) => ctx.random()],
    ["uuid", (ctx) => ctx.uuid()],
  ];

  for (const [name, call] of operations) {
    it(`${name} fails with RunCanceledError before writing`, () => {
      const run = new RunCancellation("run-1", {
        onObserved: () => undefined,
        onCleanupHookRegistered: () => undefined,
      });
      const network = new StubNetwork();
      const ctx = contextWith(run, network);
      run.observe({ notice, lease: notice.lease });
      const generator = call(ctx) as Generator<unknown, unknown, unknown>;
      expect(() => generator.next()).toThrow(RunCanceledError);
      expect(ctx.cancelled).toBe(true);
      expect(ctx.signal.aborted).toBe(true);
      expect(network.requests).toHaveLength(0);
    });
  }

  it("with() also fails after observation", () => {
    const run = new RunCancellation("run-1", {
      onObserved: () => undefined,
      onCleanupHookRegistered: () => undefined,
    });
    const ctx = contextWith(run);
    run.observe({ notice, lease: notice.lease });
    expect(() => ctx.with({ version: "v1" })).toThrow(RunCanceledError);
  });
});

describe("cleanup hooks", () => {
  function workerWith(timeoutMs: number): Worker {
    return Worker.createLocal(new StubNetwork(), "group", "worker-a", {
      cleanupTimeoutMs: timeoutMs,
    });
  }

  it("maps a returned effect to completed", async () => {
    const worker = workerWith(100);
    const run = (worker as any).runCleanupHook(() => ({
      certainty: "completed",
      evidence: "provider receipt 7",
    }));
    await expect(run).resolves.toEqual({
      outcome: "completed",
      effect: { certainty: "completed", evidence: "provider receipt 7" },
    });
  });

  it("maps a throw to failed", async () => {
    const worker = workerWith(100);
    const run = (worker as any).runCleanupHook(() => {
      throw new Error("cleanup failed");
    });
    await expect(run).resolves.toEqual({
      outcome: "failed",
      effect: {
        certainty: "unknown",
        evidence: "worker could not determine the effect",
      },
    });
  });

  it("bounds the hook and records timed_out", async () => {
    const worker = workerWith(10);
    const started = Date.now();
    const run = (worker as any).runCleanupHook(
      () => new Promise((resolve) => setTimeout(resolve, 200)),
    );
    await expect(run).resolves.toEqual({
      outcome: "timed_out",
      effect: {
        certainty: "unknown",
        evidence: "worker could not determine the effect",
      },
    });
    expect(Date.now() - started).toBeLessThan(150);
  });

  it("treats a missing effect as unknown", async () => {
    const worker = workerWith(100);
    const run = (worker as any).runCleanupHook(() => undefined);
    await expect(run).resolves.toEqual({
      outcome: "completed",
      effect: {
        certainty: "unknown",
        evidence: "worker could not determine the effect",
      },
    });
  });

  it("treats a malformed effect as unknown", async () => {
    const worker = workerWith(100);
    const run = (worker as any).runCleanupHook(() => ({ certainty: "bogus" }));
    await expect(run).resolves.toEqual({
      outcome: "completed",
      effect: {
        certainty: "unknown",
        evidence: "worker could not determine the effect",
      },
    });
  });

  it("defaults the cleanup bound to 10 seconds", () => {
    const worker = Worker.createLocal(new StubNetwork(), "group", "worker-a");
    expect((worker as any).cleanupTimeoutMs).toBe(10_000);
  });
});

describe("cancellation acknowledgement", () => {
  it("sends one acknowledgement per run and lease version", async () => {
    const network = new StubNetwork();
    const worker = Worker.createLocal(network, "group", "worker-a");
    const run = new RunCancellation("run-1", {
      onObserved: () => undefined,
      onCleanupHookRegistered: () => undefined,
    });
    run.observe({ record: cancellationRecord(), lease: { pid: "worker-a", version: 1 } });
    const acknowledge = (worker as any).acknowledgeCancellation.bind(worker);
    await acknowledge(run, 1, "completed", { certainty: "none" });
    await acknowledge(run, 1, "completed", { certainty: "none" });
    expect(
      network.requests.filter((request) => request.kind === "cancel.ack"),
    ).toHaveLength(1);
  });

  it("retries the identical ack body after a transport failure", async () => {
    const network = new StubNetwork(async (env) => {
      if (network.requests.length === 1) throw new NetworkError("lost");
      return {
        kind: env.kind,
        head: { corrId: "", status: 200, version: VERSION },
        data: {},
      };
    });
    await sendCancellationAck(network, {
      id: "run-1",
      pid: "worker-a",
      version: 1,
      effect: { certainty: "unknown", evidence: "evidence" },
      cleanup: { outcome: "completed" },
    });
    expect(network.requests).toHaveLength(2);
    expect(network.requests[1]!.data).toEqual(network.requests[0]!.data);
  });

  it("logs an ack conflict and does not retry", async () => {
    const network = new StubNetwork(async () => {
      throw Object.assign(new Error("server error: status 409"), {
        response: {
          head: { status: 409, corrId: "", version: VERSION },
          data: { code: "ack_conflict", message: "first ack retained" },
        },
      });
    });
    const warning = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    try {
      await sendCancellationAck(network, {
        id: "run-1",
        pid: "worker-a",
        version: 1,
        effect: { certainty: "none" },
        cleanup: { outcome: "completed" },
      });
      expect(network.requests).toHaveLength(1);
      expect(warning).toHaveBeenCalled();
      expect(warning.mock.calls[0]?.[0]).toContain("conflict");
      expect(AckConflictError).toBeDefined();
    } finally {
      warning.mockRestore();
    }
  });
});

describe("late cancellation discovery", () => {
  function seed(worker: Worker, id = "run-1", version = 1): RunCancellation {
    const run = new RunCancellation(id, {
      onObserved: () => undefined,
      onCleanupHookRegistered: () => undefined,
    });
    (worker as any).cancellationRuns.set(JSON.stringify([id, version]), run);
    return run;
  }

  function recordResponse(record: CancellationRecord) {
    return {
      kind: "cancel.get",
      head: { corrId: "", status: 200, version: VERSION },
      data: { cancellation: record, promise: { id: "run-1" } },
    };
  }

  it("observes a matching recorded lease once", async () => {
    const record = cancellationRecord();
    const network = new StubNetwork(async () => recordResponse(record));
    const worker = Worker.createLocal(network, "group", "worker-a");
    const run = seed(worker);
    const discover = (worker as any).discoverCancellationAfterLeaseLoss.bind(worker);
    await discover("run-1", 1);
    await discover("run-1", 1);
    expect(run.cancelled).toBe(true);
    expect(run.record).toEqual(record);
    expect(
      network.requests.filter((request) => request.kind === "cancel.get"),
    ).toHaveLength(1);
  });

  it("ignores a cancellation lost to completion with a matching lease", async () => {
    const record = cancellationRecord({
      winner: "completed_before_cancel",
      rootState: "resolved",
      lease: { pid: "worker-a", version: 1 },
    });
    const network = new StubNetwork(async () => recordResponse(record));
    const worker = Worker.createLocal(network, "group", "worker-a");
    const run = seed(worker);
    await (worker as any).discoverCancellationAfterLeaseLoss("run-1", 1);
    expect(run.cancelled).toBe(false);
    expect(run.signal.aborted).toBe(false);
    expect(run.record).toBeUndefined();
  });

  it("keeps lease-loss behavior for a different lease holder", async () => {
    const record = cancellationRecord({ lease: { pid: "worker-b", version: 1 } });
    const network = new StubNetwork(async () => recordResponse(record));
    const worker = Worker.createLocal(network, "group", "worker-a");
    const run = seed(worker);
    await (worker as any).discoverCancellationAfterLeaseLoss("run-1", 1);
    expect(run.cancelled).toBe(false);
  });

  it("keeps lease-loss behavior for a different lease version", async () => {
    const record = cancellationRecord({ lease: { pid: "worker-a", version: 2 } });
    const network = new StubNetwork(async () => recordResponse(record));
    const worker = Worker.createLocal(network, "group", "worker-a");
    const run = seed(worker);
    await (worker as any).discoverCancellationAfterLeaseLoss("run-1", 1);
    expect(run.cancelled).toBe(false);
  });

  it("treats not_found as no cancellation", async () => {
    const network = new StubNetwork(async () => {
      throw Object.assign(new Error("not found"), {
        response: {
          head: { status: 404, corrId: "", version: VERSION },
          data: { code: "not_found", message: "missing" },
        },
      });
    });
    const worker = Worker.createLocal(network, "group", "worker-a");
    const run = seed(worker);
    await expect(
      (worker as any).discoverCancellationAfterLeaseLoss("run-1", 1),
    ).resolves.toBeUndefined();
    expect(run.cancelled).toBe(false);
  });

  it("treats a parent_canceled child refusal as an observation", () => {
    const worker = Worker.createLocal(new StubNetwork(), "group", "worker-a");
    const run = new RunCancellation("run-1", {
      onObserved: () => undefined,
      onCleanupHookRegistered: () => undefined,
    });
    (worker as any).cancellationRuns.set(JSON.stringify(["run-1", 1]), run);
    (worker as any).observeParentCanceledFor("run-1", 1, "run-1");
    expect(run.cancelled).toBe(true);
    expect(run.parentId).toBe("run-1");
  });
});

describe("blocked delivery discovery", () => {
  function workerWithBlockedRun(network: StubNetwork): Worker {
    const worker = Worker.createLocal(network, "group", "worker-a");
    const run = new RunCancellation("run-1", {
      onObserved: () => undefined,
      onCleanupHookRegistered: () => undefined,
    });
    (worker as any).cancellationRuns.set(JSON.stringify(["run-1", 1]), run);
    (worker as any).blockedDeliveries.set(
      JSON.stringify(["run-1", 1]),
      new LeaseLostError("run-1", 1, new Error("lease moved")),
    );
    return worker;
  }

  const record = cancellationRecord({ lease: { pid: "worker-a", version: 1 } });
  const response = {
    kind: "cancel.get",
    head: { corrId: "", status: 200, version: VERSION },
    data: { cancellation: record, promise: { id: "run-1" } },
  };

  it("reads the cancellation before abandoning a blocked completion", async () => {
    const network = new StubNetwork(async () => response);
    const worker = workerWithBlockedRun(network);
    const error = await (worker as any)
      .fulfillTask("run-1", 1, "rejected", {})
      .catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(LeaseLostError);
    expect(
      network.requests.filter((request) => request.kind === "cancel.get"),
    ).toHaveLength(1);
  });

  it("reads the cancellation before abandoning a blocked release", async () => {
    const network = new StubNetwork(async () => response);
    const worker = workerWithBlockedRun(network);
    const error = await (worker as any)
      .releaseTask("run-1", 1)
      .catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(LeaseLostError);
    expect(
      network.requests.filter((request) => request.kind === "cancel.get"),
    ).toHaveLength(1);
  });
});

describe("cleanup tracking", () => {
  it("waits for tracked cleanup promises", async () => {
    const worker = Worker.createLocal(new StubNetwork(), "group", "worker-a");
    let finished = false;
    const pending = new Promise<void>((resolve) => {
      setTimeout(() => {
        finished = true;
        resolve();
      }, 10);
    });
    (worker as any).trackCancellationCleanup(pending);
    await (worker as any).joinCancellationCleanups();
    expect(finished).toBe(true);
    expect((worker as any).pendingCancellationCleanups.size).toBe(0);
  });
});

describe("heartbeat cancellation notices", () => {
  function workerWithRun(): { worker: Worker; run: RunCancellation } {
    const worker = Worker.createLocal(new StubNetwork(), "group", "worker-a");
    const run = new RunCancellation("run-1", {
      onObserved: () => undefined,
      onCleanupHookRegistered: () => undefined,
    });
    (worker as any).cancellationRuns.set(JSON.stringify(["run-1", 1]), run);
    return { worker, run };
  }

  it("observes a notice for the held run and lease", () => {
    const { worker, run } = workerWithRun();
    (worker as any).observeHeartbeatCancellations("run-1", 1, [notice]);
    expect(run.cancelled).toBe(true);
    expect(run.notice).toEqual(notice);
  });

  it("ignores a notice for another run", () => {
    const { worker, run } = workerWithRun();
    (worker as any).observeHeartbeatCancellations("run-1", 1, [
      { ...notice, id: "other-run" },
    ]);
    expect(run.cancelled).toBe(false);
  });

  it("ignores a notice for another lease pid", () => {
    const { worker, run } = workerWithRun();
    (worker as any).observeHeartbeatCancellations("run-1", 1, [
      { ...notice, lease: { pid: "worker-b", version: 1 } },
    ]);
    expect(run.cancelled).toBe(false);
  });

  it("ignores a notice for another lease version", () => {
    const { worker, run } = workerWithRun();
    (worker as any).observeHeartbeatCancellations("run-1", 1, [
      { ...notice, lease: { pid: "worker-a", version: 2 } },
    ]);
    expect(run.cancelled).toBe(false);
  });

  it("returns undefined from the standalone read on not_found", async () => {
    const network = new StubNetwork(async () => {
      throw Object.assign(new Error("not found"), {
        response: {
          head: { status: 404, corrId: "", version: VERSION },
          data: { code: "not_found", message: "missing" },
        },
      });
    });
    await expect(getCancellationForLease(network, "run-1")).resolves.toBeUndefined();
  });
});

describe("parent_canceled child creation", () => {
  it("reports the observation and throws the typed parent error", async () => {
    const network = new StubNetwork(async (env) => {
      if (env.kind === "promise.get") {
        throw Object.assign(new Error("not found"), {
          response: {
            head: { status: 404, corrId: "", version: VERSION },
            data: { code: "not_found", message: "missing" },
          },
        });
      }
      if (env.kind === "promise.create") {
        throw Object.assign(new Error("server error: status 409"), {
          response: {
            head: { status: 409, corrId: "", version: VERSION },
            data: {
              code: "parent_canceled",
              message: "parent run is canceled",
              parent: "run-1",
            },
          },
        });
      }
      return {
        kind: env.kind,
        head: { corrId: "", status: 200, version: VERSION },
        data: {},
      };
    });
    const observed = vi.fn();
    const ctx = contextWith();
    const gen = (function* () {
      yield* ctx.step(() => undefined);
    })();
    const error = await runCoroutine("run-1", gen, {
      network,
      codec: defaultCodec,
      pid: "worker-a",
      ttl: 1_000,
      group: "group",
      registry: new FunctionRegistry(),
      onParentCanceled: observed,
    }).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(ParentCanceledError);
    expect((error as ParentCanceledError).parentId).toBe("run-1");
    expect(observed).toHaveBeenCalledWith("run-1");
  });

  it("surfaces a task.create parent_canceled refusal as ParentCanceledError", async () => {
    const network = new StubNetwork(async (env) => {
      if (env.kind === "promise.get") {
        throw Object.assign(new Error("not found"), {
          response: {
            head: { status: 404, corrId: "", version: VERSION },
            data: { code: "not_found", message: "missing" },
          },
        });
      }
      if (env.kind === "promise.create") {
        const data = env.data as {
          id: string;
          timeoutAt: number;
          tags: Record<string, string>;
        };
        return {
          kind: env.kind,
          head: { corrId: "", status: 200, version: VERSION },
          data: {
            promise: {
              id: data.id,
              state: "pending",
              param: {},
              value: {},
              tags: data.tags,
              timeoutAt: data.timeoutAt,
              createdAt: 1,
            },
          },
        };
      }
      if (env.kind === "task.create") {
        throw Object.assign(new Error("server error: status 409"), {
          response: {
            head: { status: 409, corrId: "", version: VERSION },
            data: {
              code: "parent_canceled",
              message: "parent run is canceled",
              parent: "run-1",
            },
          },
        });
      }
      return {
        kind: env.kind,
        head: { corrId: "", status: 200, version: VERSION },
        data: {},
      };
    });
    const observed = vi.fn();
    const ctx = contextWith();
    const gen = (function* () {
      yield* ctx.rpc("remote");
    })();
    const error = await runCoroutine("run-1", gen, {
      network,
      codec: defaultCodec,
      pid: "worker-a",
      ttl: 1_000,
      group: "group",
      registry: new FunctionRegistry(),
      onParentCanceled: observed,
    }).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(ParentCanceledError);
    expect((error as ParentCanceledError).parentId).toBe("run-1");
    expect(observed).toHaveBeenCalledWith("run-1");
    expect(
      network.requests.some((request) => request.kind === "task.create"),
    ).toBe(true);
  });
});

describe("acknowledgement lease checks", () => {
  function workerWithRun(lease: { pid: string; version: number }): {
    worker: Worker;
    run: RunCancellation;
    network: StubNetwork;
  } {
    const network = new StubNetwork();
    const worker = Worker.createLocal(network, "group", "worker-a");
    const run = new RunCancellation("run-1", {
      onObserved: () => undefined,
      onCleanupHookRegistered: () => undefined,
    });
    run.observe({
      record: cancellationRecord({ lease }),
      lease,
    });
    return { worker, run, network };
  }

  it("does not acknowledge a different pid", async () => {
    const { worker, run, network } = workerWithRun({ pid: "worker-b", version: 1 });
    await (worker as any).acknowledgeCancellation(run, 1, "completed", {
      certainty: "none",
    });
    expect(network.requests).toHaveLength(0);
  });

  it("does not acknowledge a different lease version", async () => {
    const { worker, run, network } = workerWithRun({ pid: "worker-a", version: 2 });
    await (worker as any).acknowledgeCancellation(run, 1, "completed", {
      certainty: "none",
    });
    expect(network.requests).toHaveLength(0);
  });

  it("acks skipped with unknown effect when no hook is registered", async () => {
    const network = new StubNetwork();
    const worker = Worker.createLocal(network, "group", "worker-a");
    const run = new RunCancellation("run-1", {
      onObserved: () => undefined,
      onCleanupHookRegistered: () => undefined,
    });
    run.observe({
      record: cancellationRecord({ lease: { pid: "worker-a", version: 1 } }),
      lease: { pid: "worker-a", version: 1 },
    });
    await (worker as any).startCancellationCleanup(run, 1);
    const ack = network.requests.find((request) => request.kind === "cancel.ack");
    expect(ack?.data).toMatchObject({
      cleanup: { outcome: "skipped" },
      effect: {
        certainty: "unknown",
        evidence: "worker could not determine the effect",
      },
    });
  });

  it("sends the hook effect and completed outcome", async () => {
    const network = new StubNetwork();
    const worker = Worker.createLocal(network, "group", "worker-a");
    const run = new RunCancellation("run-1", {
      onObserved: () => undefined,
      onCleanupHookRegistered: () => undefined,
    });
    run.registerCleanup(() => ({
      certainty: "completed",
      evidence: "provider receipt 7",
    }));
    run.observe({
      record: cancellationRecord({ lease: { pid: "worker-a", version: 1 } }),
      lease: { pid: "worker-a", version: 1 },
    });
    await (worker as any).startCancellationCleanup(run, 1);
    const ack = network.requests.find((request) => request.kind === "cancel.ack");
    expect(ack?.data).toMatchObject({
      cleanup: { outcome: "completed" },
      effect: { certainty: "completed", evidence: "provider receipt 7" },
    });
  });
});

describe("child cancellation tags", () => {
  function tagsFor(effect: any): Record<string, string> {
    return (effect.createReq ?? effect.choice?.createReq).tags;
  }

  it("tags every normal child with workflow:parent", () => {
    const ctx = contextWith();
    const child = () => undefined;
    const effects = [
      firstEffect(ctx.step(child)),
      firstEffect(ctx.beginStep(child)),
      firstEffect(ctx.rpc("remote")),
      firstEffect(ctx.sleep(1)),
      firstEffect(ctx.now()),
      firstEffect(ctx.random()),
      firstEffect(ctx.uuid()),
      firstEffect(ctx.version("change", 1)),
    ];
    for (const effect of effects) {
      expect(tagsFor(effect)["workflow:parent"]).toBe("run-1");
    }

    const race = firstEffect(ctx.race([ctx.rpc("remote"), ctx.sleep(1)]));
    expect(race.choice.createReq.tags["workflow:parent"]).toBe("run-1");
    for (const branch of race.branches) {
      expect(branch.createReq.tags["workflow:parent"]).toBe("run-1");
    }

    const wait = firstEffect(ctx.waitFor("external", { timeoutMs: 10 }));
    expect(wait.choice.createReq.tags["workflow:parent"]).toBe("run-1");
    const timer = wait.branches.find(
      (branch: any) => branch.createReq.tags["workflow:timer"] === "true",
    );
    expect(timer.createReq.tags["workflow:parent"]).toBe("run-1");
  });

  it("marks detached children with global scope and the .d journal form", () => {
    const ctx = contextWith();
    const effect = firstEffect(ctx.detached("remote"));
    const tags = tagsFor(effect);
    expect(effect.id).toMatch(/^run-1\.d\d+$/);
    expect(tags["workflow:scope"]).toBe("global");
    expect(tags["workflow:parent"]).toBe("run-1");
  });

  it("leaves external waits outside the cancellation tree", () => {
    const ctx = contextWith();
    const effect = firstEffect(ctx.external("external-id"));
    expect(tagsFor(effect)["workflow:parent"]).toBeUndefined();
  });
});

describe("local child cancellation", () => {
  it("passes the observation to a local child context", async () => {
    const created: string[] = [];
    const network = new StubNetwork(async (env) => {
      if (env.kind === "promise.get") {
        throw Object.assign(new Error("not found"), {
          response: {
            head: { status: 404, corrId: "", version: VERSION },
            data: { code: "not_found", message: "missing" },
          },
        });
      }
      if (env.kind === "promise.create") {
        const data = env.data as {
          id: string;
          timeoutAt: number;
          tags: Record<string, string>;
        };
        created.push(data.id);
        return {
          kind: env.kind,
          head: { corrId: "", status: 200, version: VERSION },
          data: {
            promise: {
              id: data.id,
              state: "pending",
              param: {},
              value: {},
              tags: data.tags,
              timeoutAt: data.timeoutAt,
              createdAt: 1,
            },
          },
        };
      }
      return {
        kind: env.kind,
        head: { corrId: "", status: 200, version: VERSION },
        data: {},
      };
    });
    const run = new RunCancellation("run-1", {
      onObserved: () => undefined,
      onCleanupHookRegistered: () => undefined,
    });
    const ctx = contextWith(run);
    function* child(childCtx: Context) {
      run.observe({ notice, lease: notice.lease });
      yield* childCtx.step(() => "grandchild");
      return "unreachable";
    }
    function* parent() {
      yield* ctx.step(child);
      return "done";
    }
    const result = await runCoroutine("run-1", parent(), {
      network,
      codec: defaultCodec,
      pid: "worker-a",
      ttl: 1_000,
      group: "group",
      registry: new FunctionRegistry(),
      cancellation: run,
    });
    expect(result.type).toBe("error");
    expect((result as { type: "error"; error: unknown }).error).toBeInstanceOf(
      RunCanceledError,
    );
    expect(created).toContain("run-1.0");
    expect(created).not.toContain("run-1.0.0");
  });
});
