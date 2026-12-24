import { afterEach, describe, expect, it, vi } from "vitest";
import {
  Constant,
  LocalNetwork,
  Never,
  UnrecognizedReplyError,
  Worker,
  defaultCodec,
} from "../src/index.js";
import { sendTaskSuspend } from "../src/coroutine.js";
import type { Network, NetworkRequestOptions } from "../src/network.js";
import type {
  DurablePromise,
  RequestEnvelope,
  ResponseEnvelope,
  Value,
} from "../src/wire.js";

const HEAD = { corrId: "", version: "" };
const te = new TextEncoder();
const GROUP = "g";
const PID = "pid";
const TASK_ID = "t";

function recognizedConflict(): Error {
  return Object.assign(new Error("status 409: conflict"), { status: 409 });
}

function unrecognized409(kind: string): UnrecognizedReplyError {
  return new UnrecognizedReplyError({
    transport: "nats",
    reason: "status",
    status: 409,
    kind,
  });
}

/**
 * Routes one request kind to a scripted reply. Any other task mutation is
 * recorded and refused so a worker that wrongly releases cannot spin on the
 * in-memory network's immediate redelivery.
 */
class ScriptedNetwork implements Network {
  readonly sent: string[] = [];

  constructor(
    private readonly targetKind: string,
    private readonly fallback: LocalNetwork,
    private readonly reply: () => never,
    private readonly passthrough: ReadonlySet<string> = new Set(),
  ) {}

  async send<D, R>(
    env: RequestEnvelope<D>,
    options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>> {
    this.sent.push(env.kind);
    if (env.kind === this.targetKind) return this.reply();
    if (
      env.kind.startsWith("task.") &&
      env.kind !== "task.acquire" &&
      !this.passthrough.has(env.kind)
    ) {
      throw new UnrecognizedReplyError({
        transport: "nats",
        reason: "status",
        status: 500,
        kind: env.kind,
      });
    }
    return this.fallback.send<D, R>(env);
  }

  subscribe(subject: string, cb: (raw: Uint8Array) => void): Promise<() => void> {
    return this.fallback.subscribe(subject, cb);
  }

  publish(subject: string, data: Uint8Array): Promise<void> {
    return this.fallback.publish(subject, data);
  }

  close(): Promise<void> {
    return this.fallback.close();
  }
}

/**
 * Fails the settlement with a transport style error, so the worker falls back
 * to releasing the task, and scripts the reply to that release.
 */
class FailedSettlementNetwork extends ScriptedNetwork {
  override async send<D, R>(
    env: RequestEnvelope<D>,
    options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>> {
    if (env.kind === "task.fulfill") {
      this.sent.push(env.kind);
      throw Object.assign(new Error("status 503: unavailable"), { status: 503 });
    }
    return super.send<D, R>(env, options);
  }
}

function executeMsg(taskId: string, version: number): Uint8Array {
  return te.encode(
    JSON.stringify({
      kind: "execute",
      head: { serverUrl: "" },
      data: { task: { id: taskId, version } },
    }),
  );
}

async function seedTask(
  network: LocalNetwork,
  taskId: string,
  fnName: string,
  param: Value = defaultCodec.encode([]),
): Promise<void> {
  const action = {
    kind: "promise.create",
    head: HEAD,
    data: {
      id: taskId,
      timeoutAt: Date.now() + 60_000,
      param,
      tags: { "workflow:fn": fnName, "workflow:target": `workers.${GROUP}` },
    },
  };
  const response = await network.send<unknown, { task: { version: number } }>({
    kind: "task.create",
    head: HEAD,
    data: { pid: PID, ttl: 30_000, action },
  });
  await network.send({
    kind: "task.release",
    head: HEAD,
    data: { id: taskId, version: response.data.task.version },
  });
}

async function taskState(
  network: LocalNetwork,
  taskId: string,
): Promise<{ state: string; version: number }> {
  const tasks = (
    network as unknown as {
      tasks: Map<string, { state: string; version: number }>;
    }
  ).tasks;
  const task = tasks.get(taskId);
  if (!task) throw new Error(`local task ${taskId} is missing`);
  return { state: task.state, version: task.version };
}

async function promiseState(
  network: LocalNetwork,
  promiseId: string,
): Promise<DurablePromise | undefined> {
  try {
    const response = await network.send<{ id: string }, { promise: DurablePromise }>({
      kind: "promise.get",
      head: HEAD,
      data: { id: promiseId },
    });
    return response.data.promise;
  } catch {
    return undefined;
  }
}

function retryCount(worker: Worker, taskId: string): number {
  return (worker as unknown as { attemptCounts: Map<string, number> }).attemptCounts.has(
    taskId,
  )
    ? (worker as unknown as { attemptCounts: Map<string, number> }).attemptCounts.get(taskId)!
    : 0;
}

async function drain(worker: Worker): Promise<void> {
  const active = (worker as unknown as { activeDeliveries: Set<Promise<void>> })
    .activeDeliveries;
  await vi.waitFor(
    () => {
      expect(active.size).toBe(0);
    },
    { timeout: 2_000, interval: 5 },
  );
}

function captureConsole(): {
  warnings: string[];
  errors: string[];
  debug: string[];
  restore: () => void;
} {
  const warnings: string[] = [];
  const errors: string[] = [];
  const debug: string[] = [];
  const warn = vi.spyOn(console, "warn").mockImplementation((...args: unknown[]) => {
    warnings.push(args.map(String).join(" "));
  });
  const error = vi.spyOn(console, "error").mockImplementation((...args: unknown[]) => {
    errors.push(args.map(String).join(" "));
  });
  const debugSpy = vi.spyOn(console, "debug").mockImplementation((...args: unknown[]) => {
    debug.push(args.map(String).join(" "));
  });
  return {
    warnings,
    errors,
    debug,
    restore: () => {
      warn.mockRestore();
      error.mockRestore();
      debugSpy.mockRestore();
    },
  };
}

function ownershipWarnings(warnings: string[]): string[] {
  return warnings.filter((line) => line.includes("ownership lost"));
}

async function withWorker(
  network: Network,
  register: (worker: Worker) => void,
  run: (worker: Worker) => Promise<void>,
  ttl = 60_000,
): Promise<void> {
  const worker = Worker.createLocal(network, GROUP, PID, { ttl });
  register(worker);
  await worker.start();
  try {
    await run(worker);
  } finally {
    await worker.stop();
  }
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe("recognized task mutation conflicts fence the previous owner", () => {
  it("acquire conflict does not run the handler", async () => {
    const fallback = new LocalNetwork();
    await seedTask(fallback, TASK_ID, "wf");
    const network = new ScriptedNetwork("task.acquire", fallback, () => {
      throw recognizedConflict();
    });
    const logs = captureConsole();
    let calls = 0;

    await withWorker(network, (worker) => {
      worker.register("wf", async () => {
        calls++;
        return "done";
      });
    }, async () => {
      await fallback.publish(`workers.${GROUP}`, executeMsg(TASK_ID, 1));
      await vi.waitFor(() => expect(network.sent).toContain("task.acquire"));
    });

    expect(calls).toBe(0);
    expect(network.sent).toEqual(["task.acquire"]);
    expect(ownershipWarnings(logs.warnings)).toHaveLength(0);
    expect(logs.errors.filter((line) => line.includes("409"))).toHaveLength(0);
  });

  it("fulfill conflict stops a plain handler without retry or failure report", async () => {
    const fallback = new LocalNetwork();
    await seedTask(fallback, TASK_ID, "wf");
    const network = new ScriptedNetwork("task.fulfill", fallback, () => {
      throw recognizedConflict();
    });
    const logs = captureConsole();
    let calls = 0;

    await withWorker(network, (worker) => {
      worker.register("wf", async () => {
        calls++;
        return "done";
      });
    }, async (worker) => {
      await fallback.publish(`workers.${GROUP}`, executeMsg(TASK_ID, 1));
      await vi.waitFor(() => expect(network.sent).toContain("task.fulfill"));
      await drain(worker);
      expect(retryCount(worker, TASK_ID)).toBe(0);
    });

    expect(calls).toBe(1);
    expect(network.sent.filter((kind) => kind === "task.fulfill")).toHaveLength(1);
    expect(network.sent).not.toContain("task.release");
    expect((await taskState(fallback, TASK_ID)).state).toBe("acquired");
    expect((await promiseState(fallback, TASK_ID))?.state).toBe("pending");
    const fencing = ownershipWarnings(logs.warnings);
    expect(fencing).toHaveLength(1);
    expect(fencing[0]).toContain(`task_id=${TASK_ID}`);
    expect(fencing[0]).not.toContain("done");
    expect(fencing[0]).not.toContain("conflict");
    expect(logs.errors.filter((line) => line.includes("409"))).toHaveLength(0);
  });

  it("fulfill conflict stops a generator workflow after one step run", async () => {
    const fallback = new LocalNetwork();
    await seedTask(fallback, TASK_ID, "wf");
    const network = new ScriptedNetwork("task.fulfill", fallback, () => {
      throw recognizedConflict();
    });
    const logs = captureConsole();
    let handlerCalls = 0;
    let stepCalls = 0;

    await withWorker(network, (worker) => {
      worker.register("wf", function* (ctx) {
        handlerCalls++;
        const value = yield* ctx.step(async () => {
          stepCalls++;
          return 7;
        });
        return value;
      });
    }, async (worker) => {
      await fallback.publish(`workers.${GROUP}`, executeMsg(TASK_ID, 1));
      await vi.waitFor(() => expect(network.sent).toContain("task.fulfill"));
      await drain(worker);
    });

    expect(handlerCalls).toBe(1);
    expect(stepCalls).toBe(1);
    expect(network.sent.filter((kind) => kind === "task.fulfill")).toHaveLength(1);
    expect(network.sent).not.toContain("task.release");
    expect((await promiseState(fallback, TASK_ID))?.state).toBe("pending");
    expect(ownershipWarnings(logs.warnings)).toHaveLength(1);
  });

  it("sends the settlement exactly once", async () => {
    const fallback = new LocalNetwork();
    await seedTask(fallback, TASK_ID, "wf");
    const network = new ScriptedNetwork("task.fulfill", fallback, () => {
      throw recognizedConflict();
    });

    await withWorker(network, (worker) => {
      worker.register("wf", async () => "done");
    }, async (worker) => {
      await fallback.publish(`workers.${GROUP}`, executeMsg(TASK_ID, 1));
      await vi.waitFor(() => expect(network.sent).toContain("task.fulfill"));
      await drain(worker);
    });

    expect(network.sent.filter((kind) => kind === "task.fulfill")).toHaveLength(1);
    expect(network.sent).not.toContain("task.release");
  });

  it("rejected settlement conflict leaves the promise pending", async () => {
    const fallback = new LocalNetwork();
    await seedTask(fallback, TASK_ID, "wf");
    const network = new ScriptedNetwork("task.fulfill", fallback, () => {
      throw recognizedConflict();
    });
    const logs = captureConsole();
    let calls = 0;

    await withWorker(network, (worker) => {
      worker.register(
        "wf",
        async () => {
          calls++;
          throw new Error("boom");
        },
        { retry: new Never() },
      );
    }, async (worker) => {
      await fallback.publish(`workers.${GROUP}`, executeMsg(TASK_ID, 1));
      await vi.waitFor(() => expect(network.sent).toContain("task.fulfill"));
      await drain(worker);
      expect(retryCount(worker, TASK_ID)).toBe(0);
    });

    expect(calls).toBe(1);
    expect(network.sent.filter((kind) => kind === "task.fulfill")).toHaveLength(1);
    expect(network.sent).not.toContain("task.release");
    expect((await promiseState(fallback, TASK_ID))?.state).toBe("pending");
    expect(ownershipWarnings(logs.warnings)).toHaveLength(1);
    expect(logs.errors.filter((line) => line.includes("409"))).toHaveLength(0);
  });

  it("release conflict is sent once and forgets the attempt", async () => {
    const fallback = new LocalNetwork();
    await seedTask(fallback, TASK_ID, "wf");
    const network = new ScriptedNetwork("task.release", fallback, () => {
      throw recognizedConflict();
    });
    const logs = captureConsole();
    let calls = 0;

    await withWorker(network, (worker) => {
      worker.register(
        "wf",
        async () => {
          calls++;
          throw new Error("boom");
        },
        { retry: new Constant({ maxAttempts: 3, delayMs: 0 }) },
      );
    }, async (worker) => {
      await fallback.publish(`workers.${GROUP}`, executeMsg(TASK_ID, 1));
      await vi.waitFor(() => expect(network.sent).toContain("task.release"));
      await drain(worker);
      expect(retryCount(worker, TASK_ID)).toBe(0);
    });

    expect(calls).toBe(1);
    expect(network.sent.filter((kind) => kind === "task.release")).toHaveLength(1);
    expect(network.sent).not.toContain("task.fulfill");
    expect((await promiseState(fallback, TASK_ID))?.state).toBe("pending");
    expect(ownershipWarnings(logs.warnings)).toHaveLength(1);
  });

  it("release conflict from a generator retry leaves the promise pending", async () => {
    const fallback = new LocalNetwork();
    await seedTask(fallback, TASK_ID, "wf");
    const network = new ScriptedNetwork("task.release", fallback, () => {
      throw recognizedConflict();
    });
    const logs = captureConsole();
    let calls = 0;

    await withWorker(network, (worker) => {
      worker.register(
        "wf",
        function* () {
          calls++;
          throw new Error("boom");
        },
        { retry: new Constant({ maxAttempts: 3, delayMs: 0 }) },
      );
    }, async (worker) => {
      await fallback.publish(`workers.${GROUP}`, executeMsg(TASK_ID, 1));
      await vi.waitFor(() => expect(network.sent).toContain("task.release"));
      await drain(worker);
      expect(retryCount(worker, TASK_ID)).toBe(0);
    });

    expect(calls).toBe(1);
    expect(network.sent.filter((kind) => kind === "task.release")).toHaveLength(1);
    expect(network.sent).not.toContain("task.fulfill");
    expect((await promiseState(fallback, TASK_ID))?.state).toBe("pending");
    expect(ownershipWarnings(logs.warnings)).toHaveLength(1);
  });

  it("suspend conflict stops a generator without release or fulfill", async () => {
    const fallback = new LocalNetwork();
    await seedTask(fallback, TASK_ID, "wf");
    const network = new ScriptedNetwork("task.suspend", fallback, () => {
      throw recognizedConflict();
    });
    const logs = captureConsole();
    let calls = 0;

    await withWorker(network, (worker) => {
      worker.register("wf", function* (ctx) {
        calls++;
        yield* ctx.sleep(60_000);
        return "done";
      });
    }, async (worker) => {
      await fallback.publish(`workers.${GROUP}`, executeMsg(TASK_ID, 1));
      await vi.waitFor(() => expect(network.sent).toContain("task.suspend"));
      await drain(worker);
      expect(retryCount(worker, TASK_ID)).toBe(0);
    });

    expect(calls).toBe(1);
    expect(network.sent.filter((kind) => kind === "task.suspend")).toHaveLength(1);
    expect(network.sent).not.toContain("task.release");
    expect(network.sent).not.toContain("task.fulfill");
    expect((await promiseState(fallback, TASK_ID))?.state).toBe("pending");
    expect(ownershipWarnings(logs.warnings)).toHaveLength(1);
  });

  it("heartbeat conflict stops the loop and blocks settlement", async () => {
    const fallback = new LocalNetwork();
    await seedTask(fallback, TASK_ID, "wf");
    const network = new ScriptedNetwork("task.heartbeat", fallback, () => {
      throw recognizedConflict();
    });
    const logs = captureConsole();
    let calls = 0;
    let releaseGate: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => {
      releaseGate = resolve;
    });
    let markStarted: () => void = () => undefined;
    const started = new Promise<void>((resolve) => {
      markStarted = resolve;
    });

    await withWorker(network, (worker) => {
      worker.register("wf", async () => {
        calls++;
        markStarted();
        await gate;
        return "done";
      });
    }, async (worker) => {
      await fallback.publish(`workers.${GROUP}`, executeMsg(TASK_ID, 1));
      await started;
      const task = await taskState(fallback, TASK_ID);
      await (
        worker as unknown as {
          sendHeartbeat(id: string, version: number): Promise<void>;
        }
      ).sendHeartbeat(TASK_ID, task.version);
      releaseGate();
      await drain(worker);
      expect(retryCount(worker, TASK_ID)).toBe(0);
    });

    expect(calls).toBe(1);
    expect(network.sent.filter((kind) => kind === "task.heartbeat")).toHaveLength(1);
    expect(network.sent).not.toContain("task.fulfill");
    expect(network.sent).not.toContain("task.release");
    const heartbeatWarnings = logs.warnings.filter((line) =>
      line.includes("heartbeat refused"),
    );
    expect(heartbeatWarnings).toHaveLength(1);
    expect(ownershipWarnings(logs.warnings)).toHaveLength(2);
    expect(
      logs.warnings.filter((line) => line.includes("task ownership lost")),
    ).toHaveLength(1);
  });

  it("settlement conflict stops the heartbeat for that task version", async () => {
    const fallback = new LocalNetwork();
    await seedTask(fallback, TASK_ID, "wf");
    const network = new ScriptedNetwork("task.fulfill", fallback, () => {
      throw recognizedConflict();
    }, new Set(["task.heartbeat"]));
    let calls = 0;
    let releaseGate: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => {
      releaseGate = resolve;
    });
    let markStarted: () => void = () => undefined;
    const started = new Promise<void>((resolve) => {
      markStarted = resolve;
    });

    await withWorker(network, (worker) => {
      worker.register("wf", async () => {
        calls++;
        markStarted();
        await gate;
        return "done";
      });
    }, async (worker) => {
      await fallback.publish(`workers.${GROUP}`, executeMsg(TASK_ID, 1));
      await started;
      await vi.waitFor(
        () => {
          expect(network.sent.filter((kind) => kind === "task.heartbeat").length).toBeGreaterThan(0);
        },
        { timeout: 3_000, interval: 25 },
      );
      releaseGate();
      await vi.waitFor(() => expect(network.sent).toContain("task.fulfill"));
      await drain(worker);
      const inFlight = (worker as unknown as {
        inFlight: Map<string, { version: number }>;
      }).inFlight;
      expect(inFlight.has(TASK_ID)).toBe(false);
      const sent = network.sent.filter((kind) => kind === "task.heartbeat").length;
      await new Promise((resolve) => setTimeout(resolve, 1_200));
      expect(network.sent.filter((kind) => kind === "task.heartbeat")).toHaveLength(sent);
      expect(calls).toBe(1);
    }, 2_000);
  });

  it("a heartbeat stop for an old version leaves a newer version beating", async () => {
    const fallback = new LocalNetwork();
    const worker = Worker.createLocal(fallback, GROUP, PID, { ttl: 60_000 });
    const internals = worker as unknown as {
      startHeartbeat(id: string, version: number, ttl: number): void;
      stopHeartbeat(id: string, version?: number): void;
      inFlight: Map<string, { version: number; intervalHandle: ReturnType<typeof setInterval> }>;
      retireHeartbeats(): Promise<void>;
    };
    internals.startHeartbeat(TASK_ID, 1, 60_000);
    const first = internals.inFlight.get(TASK_ID)!.intervalHandle;
    const clear = vi.spyOn(global, "clearInterval");
    internals.startHeartbeat(TASK_ID, 2, 60_000);
    expect(clear).toHaveBeenCalledWith(first);
    internals.stopHeartbeat(TASK_ID, 1);
    expect(internals.inFlight.get(TASK_ID)?.version).toBe(2);
    internals.stopHeartbeat(TASK_ID, 2);
    expect(internals.inFlight.has(TASK_ID)).toBe(false);
    await internals.retireHeartbeats();
  });

  // A reply can arrive after the task was acquired again under a newer
  // version. Only the version that was refused may lose its heartbeat.
  it.each([
    ["a recognized conflict", () => recognizedConflict()],
    ["an unrecognized reply", () => unrecognized409("task.heartbeat")],
  ])(
    "a heartbeat refused with %s stops that version only",
    async (_name, failure) => {
      const fallback = new LocalNetwork();
      const network = new ScriptedNetwork("task.heartbeat", fallback, () => {
        throw failure();
      });
      const logs = captureConsole();

      await withWorker(network, () => undefined, async (worker) => {
        const internals = worker as unknown as {
          startHeartbeat(id: string, version: number, ttl: number): void;
          sendHeartbeat(id: string, version: number): Promise<void>;
          inFlight: Map<string, { version: number }>;
        };
        internals.startHeartbeat(TASK_ID, 2, 60_000);
        await internals.sendHeartbeat(TASK_ID, 1);
        expect(internals.inFlight.get(TASK_ID)?.version).toBe(2);
        await internals.sendHeartbeat(TASK_ID, 2);
        expect(internals.inFlight.has(TASK_ID)).toBe(false);
      });

      logs.restore();
    },
  );

  it("a second refused heartbeat for the same version warns once", async () => {
    const fallback = new LocalNetwork();
    const network = new ScriptedNetwork("task.heartbeat", fallback, () => {
      throw recognizedConflict();
    });
    const logs = captureConsole();

    await withWorker(network, () => undefined, async (worker) => {
      const internals = worker as unknown as {
        sendHeartbeat(id: string, version: number): Promise<void>;
      };
      await internals.sendHeartbeat(TASK_ID, 1);
      await internals.sendHeartbeat(TASK_ID, 1);
      await internals.sendHeartbeat(TASK_ID, 2);
    });

    const refused = logs.warnings.filter((line) => line.includes("heartbeat refused"));
    expect(refused.filter((line) => line.includes("version=1"))).toHaveLength(1);
    expect(refused.filter((line) => line.includes("version=2"))).toHaveLength(1);
  });

  it("a finished delivery leaves a newer version of the same task beating", async () => {
    const fallback = new LocalNetwork();
    await seedTask(fallback, TASK_ID, "wf");
    let releaseGate: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => {
      releaseGate = resolve;
    });
    let markStarted: () => void = () => undefined;
    const started = new Promise<void>((resolve) => {
      markStarted = resolve;
    });

    await withWorker(fallback, (worker) => {
      worker.register("wf", async () => {
        markStarted();
        await gate;
        return "done";
      });
    }, async (worker) => {
      const internals = worker as unknown as {
        startHeartbeat(id: string, version: number, ttl: number): void;
        inFlight: Map<string, { version: number }>;
      };
      await fallback.publish(`workers.${GROUP}`, executeMsg(TASK_ID, 1));
      await started;
      const newer = internals.inFlight.get(TASK_ID)!.version + 1;
      internals.startHeartbeat(TASK_ID, newer, 60_000);
      releaseGate();
      await drain(worker);
      expect(internals.inFlight.get(TASK_ID)?.version).toBe(newer);
    });
  });

  it("fulfill conflict for an unregistered handler warns once without release", async () => {
    const fallback = new LocalNetwork();
    await seedTask(fallback, TASK_ID, "missing");
    const network = new ScriptedNetwork("task.fulfill", fallback, () => {
      throw recognizedConflict();
    });
    const logs = captureConsole();

    await withWorker(network, (worker) => {
      worker.register("other", async () => "ok");
    }, async (worker) => {
      await fallback.publish(`workers.${GROUP}`, executeMsg(TASK_ID, 1));
      await vi.waitFor(() => expect(network.sent).toContain("task.fulfill"));
      await drain(worker);
      expect(retryCount(worker, TASK_ID)).toBe(0);
    });

    expect(network.sent.filter((kind) => kind === "task.fulfill")).toHaveLength(1);
    expect(network.sent).not.toContain("task.release");
    expect(ownershipWarnings(logs.warnings)).toHaveLength(1);
  });

  it("release conflict after a failed settlement warns once", async () => {
    const fallback = new LocalNetwork();
    await seedTask(fallback, TASK_ID, "wf");
    const network = new FailedSettlementNetwork("task.release", fallback, () => {
      throw recognizedConflict();
    });
    const logs = captureConsole();
    let calls = 0;

    await withWorker(network, (worker) => {
      worker.register("wf", async () => {
        calls++;
        return "done";
      });
    }, async (worker) => {
      await fallback.publish(`workers.${GROUP}`, executeMsg(TASK_ID, 1));
      await vi.waitFor(() => expect(network.sent).toContain("task.release"));
      await drain(worker);
      expect(retryCount(worker, TASK_ID)).toBe(0);
    });

    expect(calls).toBe(1);
    expect(network.sent.filter((kind) => kind === "task.fulfill")).toHaveLength(1);
    expect(network.sent.filter((kind) => kind === "task.release")).toHaveLength(1);
    expect(ownershipWarnings(logs.warnings)).toHaveLength(1);
  });
});

describe("409 meanings stay distinct", () => {
  it("an unrecognized 409 on fulfill is not fencing", async () => {
    const fallback = new LocalNetwork();
    await seedTask(fallback, TASK_ID, "wf");
    const network = new ScriptedNetwork("task.fulfill", fallback, () => {
      throw unrecognized409("task.fulfill");
    });
    const logs = captureConsole();
    let calls = 0;

    await withWorker(network, (worker) => {
      worker.register("wf", async () => {
        calls++;
        return "done";
      });
    }, async (worker) => {
      await fallback.publish(`workers.${GROUP}`, executeMsg(TASK_ID, 1));
      await vi.waitFor(() => expect(network.sent).toContain("task.fulfill"));
      await drain(worker);
      expect(retryCount(worker, TASK_ID)).toBe(0);
    });

    expect(calls).toBe(1);
    expect(network.sent.filter((kind) => kind === "task.fulfill")).toHaveLength(1);
    expect(network.sent).not.toContain("task.release");
    expect((await promiseState(fallback, TASK_ID))?.state).toBe("pending");
    expect(ownershipWarnings(logs.warnings)).toHaveLength(0);
    expect(logs.errors.filter((line) => line.includes("unrecognized reply"))).toHaveLength(1);
  });

  it("an unrecognized 409 on suspend is not LeaseLostError", async () => {
    const fallback = new LocalNetwork();
    const network = new ScriptedNetwork("task.suspend", fallback, () => {
      throw unrecognized409("task.suspend");
    });

    await expect(
      sendTaskSuspend(TASK_ID, 1, ["child"], network),
    ).rejects.toBeInstanceOf(UnrecognizedReplyError);
  });

  it("a 409 on a child promise settlement stays idempotent success", async () => {
    const fallback = new LocalNetwork();
    await seedTask(fallback, TASK_ID, "wf");
    const network = new ScriptedNetwork(
      "promise.settle",
      fallback,
      () => {
        throw recognizedConflict();
      },
      new Set(["task.fulfill"]),
    );
    const logs = captureConsole();
    let handlerCalls = 0;
    let stepCalls = 0;

    await withWorker(network, (worker) => {
      worker.register("wf", function* (ctx) {
        handlerCalls++;
        const value = yield* ctx.step(async () => {
          stepCalls++;
          return 11;
        });
        return value;
      });
    }, async (worker) => {
      await fallback.publish(`workers.${GROUP}`, executeMsg(TASK_ID, 1));
      await vi.waitFor(() => expect(network.sent).toContain("task.fulfill"));
      await drain(worker);
    });

    expect(handlerCalls).toBe(1);
    expect(stepCalls).toBe(1);
    expect(network.sent.filter((kind) => kind === "task.fulfill")).toHaveLength(1);
    expect(network.sent).not.toContain("task.release");
    expect((await promiseState(fallback, TASK_ID))?.state).toBe("resolved");
    expect(ownershipWarnings(logs.warnings)).toHaveLength(0);
  });
});
