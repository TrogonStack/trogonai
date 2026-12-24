import { describe, expect, it } from "vitest";

import {
  Client,
  Constant,
  Exponential,
  LocalClock,
  LocalNetwork,
  Never,
  RETRY_ACCOUNTING_CAPABILITY,
  RetryPolicyConfigurationError,
  Worker,
  classifyRetryFailure,
  defineWorkflow,
  discoverEngine,
  retryAfterMs,
  retryPolicyId,
} from "../src/index.js";
import {
  InterruptedError,
  LeaseLostError,
  NetworkError,
  ResultWaitTimeoutError,
  RETRY_POLICY_MISMATCH_CODE,
} from "../src/errors.js";
import type {
  RequestEnvelope,
  ResponseEnvelope,
  TaskReleaseData,
} from "../src/wire.js";
import {
  createReleasedTask,
  executeMessage,
} from "./operationalEventsTestUtils.js";
import { getPromise } from "./helpers/replayHarness.js";

const HEAD = { corrId: "", version: "" };

class ReleaseCaptureNetwork extends LocalNetwork {
  readonly releases: TaskReleaseData[] = [];

  constructor(retryAccounting: boolean) {
    super({ retryAccounting });
  }

  override async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    if (env.kind === "task.release") {
      this.releases.push(env.data as TaskReleaseData);
    }
    return super.send(env);
  }
}

async function acquire(
  network: LocalNetwork,
  id: string,
  version: number,
  pid = "worker-b",
): Promise<{ task: { version: number; attemptCount?: number } }> {
  const response = await network.send<
    unknown,
    { task: { version: number; attemptCount?: number } }
  >({
    kind: "task.acquire",
    head: HEAD,
    data: { id, version, pid, ttl: 30_000 },
  });
  return response.data;
}

describe("retry policy identity", () => {
  it("is stable for built-in policies and changes with their configuration", () => {
    const policy = new Constant({ maxAttempts: 3, delayMs: 50 });
    expect(retryPolicyId(policy)).toBe(retryPolicyId(new Constant({ maxAttempts: 3, delayMs: 50 })));
    expect(retryPolicyId(policy)).not.toBe(
      retryPolicyId(new Constant({ maxAttempts: 3, delayMs: 51 })),
    );
    expect(retryPolicyId(new Never())).toBe("never");
    expect(retryPolicyId(new Exponential({ maxAttempts: 3 }))).not.toBe(
      retryPolicyId(new Exponential({ maxAttempts: 4 })),
    );
    expect(retryPolicyId(new Exponential({ maxAttempts: 3, jitter: true }))).not.toBe(
      retryPolicyId(new Exponential({ maxAttempts: 3, jitter: false })),
    );
  });

  it("uses an explicit custom id and keeps it when the implementation changes", () => {
    const explicit = { policyId: "charge-v2", nextDelayMs: () => null };
    expect(retryPolicyId(explicit)).toBe("charge-v2");

    const changed = {
      policyId: "charge-v2",
      nextDelayMs: (attempt: number) => (attempt === 0 ? 0 : 10),
    };
    expect(retryPolicyId(changed)).toBe("charge-v2");
  });

  it("refuses a custom policy without an explicit id", () => {
    expect(() => retryPolicyId({ nextDelayMs: () => null })).toThrow(
      RetryPolicyConfigurationError,
    );
  });

  it("refuses an empty explicit custom id", () => {
    expect(() => retryPolicyId({ policyId: "", nextDelayMs: () => null })).toThrow(
      RetryPolicyConfigurationError,
    );
  });

  it("reports the rejected id for each invalid custom id", () => {
    const cases: Array<[unknown, string | undefined]> = [
      [42, undefined],
      ["", ""],
      ["x".repeat(257), "x".repeat(257)],
      ["charge\0v2", "charge\0v2"],
    ];
    for (const [policyId, reported] of cases) {
      let caught: unknown;
      try {
        retryPolicyId({ policyId: policyId as string, nextDelayMs: () => null });
      } catch (error) {
        caught = error;
      }
      expect(caught).toBeInstanceOf(RetryPolicyConfigurationError);
      const error = caught as RetryPolicyConfigurationError;
      expect(error.name).toBe("RetryPolicyConfigurationError");
      expect(error.policyId).toBe(reported);
    }
  });

  it("accepts a custom id of exactly 256 bytes", () => {
    const policyId = "x".repeat(256);
    expect(retryPolicyId({ policyId, nextDelayMs: () => null })).toBe(policyId);
  });
});

describe("retry policy configuration", () => {
  it("refuses a custom policy without policyId at registration", () => {
    const client = Client.local({ group: "custom-retry-config" });
    expect(() =>
      client.register("job", async () => "ok", {
        retry: { nextDelayMs: () => null },
      }),
    ).toThrow(RetryPolicyConfigurationError);

    const worker = Worker.createLocal(new LocalNetwork(), "custom-retry-config", "worker");
    expect(() =>
      worker.register("job", async () => "ok", {
        retry: { nextDelayMs: () => null },
      }),
    ).toThrow(RetryPolicyConfigurationError);
  });

  it("refuses a custom policy without policyId when registering a workflow definition", () => {
    const client = Client.local({ group: "custom-retry-config" });
    const definition = defineWorkflow<number, number>("custom-retry.definition");
    expect(() =>
      client.register(definition, async (value: number) => value, {
        retry: { nextDelayMs: () => null },
      }),
    ).toThrow(RetryPolicyConfigurationError);
  });

  it("refuses a custom policy without policyId when discovering the engine directly", async () => {
    await expect(
      discoverEngine(new LocalNetwork(), { retry: { nextDelayMs: () => null } }),
    ).rejects.toThrow(RetryPolicyConfigurationError);
  });

  it("refuses a custom discovery policy without policyId at worker construction", () => {
    expect(() =>
      Worker.createLocal(new LocalNetwork(), "custom-retry-config", "worker", {
        discoveryRetry: { nextDelayMs: () => null },
      }),
    ).toThrow(RetryPolicyConfigurationError);
  });

  it("accepts a custom policy with an explicit id at registration", () => {
    const client = Client.local({ group: "custom-retry-config" });
    expect(() =>
      client.register("job", async () => "ok", {
        retry: { policyId: "charge-v2", nextDelayMs: () => null },
      }),
    ).not.toThrow();
  });
});

describe("retry failure classification", () => {
  it("maps SDK failure kinds to the engine vocabulary", () => {
    expect(classifyRetryFailure(new Error("boom"))).toBe("business");
    expect(classifyRetryFailure(new InterruptedError("child"))).toBe(
      "unknown_provider_outcome",
    );
    expect(classifyRetryFailure(new ResultWaitTimeoutError("p", 1))).toBe("timeout");
    expect(classifyRetryFailure(Object.assign(new Error("t"), { name: "TimeoutError" }))).toBe(
      "timeout",
    );
    expect(classifyRetryFailure(Object.assign(new Error("a"), { name: "AbortError" }))).toBe(
      "cancellation",
    );
    expect(classifyRetryFailure(new NetworkError("down"))).toBe("infrastructure");
    expect(classifyRetryFailure(new LeaseLostError("t", 1))).toBe("lease_loss");
  });

  it("normalizes policy delays to the engine retry window", () => {
    expect(retryAfterMs(1.9)).toBe(1);
    expect(retryAfterMs(-5)).toBe(0);
    expect(retryAfterMs(Number.NaN)).toBe(0);
    expect(retryAfterMs(Number.POSITIVE_INFINITY)).toBe(31_536_000_000);
    expect(retryAfterMs(31_536_000_001)).toBe(31_536_000_000);
  });
});

describe("local retry envelope", () => {
  it("is absent unless the local capability is enabled", async () => {
    const network = new LocalNetwork();
    expect(network.capabilities.taskRetryAccounting).toBe(false);
    const version = await createReleasedTask(network, "local-fallback", "wf", "g");
    const acquired = await acquire(network, "local-fallback", version);
    expect(acquired.task.attemptCount).toBeUndefined();
  });

  it("retains the envelope on release and lease expiry", async () => {
    const clock = new LocalClock(1_000);
    const network = new LocalNetwork({ clock, retryAccounting: true });
    expect(network.capabilities.taskRetryAccounting).toBe(true);
    const version = await createReleasedTask(network, "local-durable", "wf", "g");

    const first = await acquire(network, "local-durable", version, "worker-a");
    await network.send({
      kind: "task.release",
      head: HEAD,
      data: {
        id: "local-durable",
        version: first.task.version,
        retry: {
          policyId: "policy-a",
          failureClass: "business",
          retryAfter: 0,
        },
      },
    });

    const second = await acquire(network, "local-durable", first.task.version, "worker-b");
    expect(second.task.attemptCount).toBe(1);
    expect(second.task).toMatchObject({
      policyId: "policy-a",
      failureClass: "business",
      nextRetryAt: 1_000,
    });

    const mismatch = await network
      .send({
        kind: "task.release",
        head: HEAD,
        data: {
          id: "local-durable",
          version: second.task.version,
          retry: {
            policyId: "policy-b",
            failureClass: "business",
            retryAfter: 0,
          },
        },
      })
      .catch((error: unknown) => error);
    expect(mismatch).toMatchObject({
      status: 409,
      response: {
        data: {
          code: RETRY_POLICY_MISMATCH_CODE,
          expectedPolicyId: "policy-a",
          providedPolicyId: "policy-b",
        },
      },
    });

    await clock.advanceBy(31_000);
    await network.runDueTimers();
    const third = await acquire(network, "local-durable", second.task.version, "worker-c");
    expect(third.task.attemptCount).toBe(1);
    expect(third.task).toMatchObject({ policyId: "policy-a" });
  });
});

describe("worker run-wide retry accounting", () => {
  it("sends a retry decision on the first application failure", async () => {
    class StopAfterRetryRelease extends LocalNetwork {
      readonly releases: TaskReleaseData[] = [];
      armed = false;

      constructor() {
        super({ retryAccounting: true });
      }

      override async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
        if (env.kind === "task.release") {
          if (this.armed) {
            this.releases.push(env.data as TaskReleaseData);
            throw Object.assign(new Error("lease moved"), { status: 409 });
          }
        }
        return super.send(env);
      }
    }

    const network = new StopAfterRetryRelease();
    const group = "durable-release-decision";
    const taskId = "durable-release-decision-task";
    const retry = new Constant({ maxAttempts: 2, delayMs: 0 });
    const worker = Worker.createLocal(network, group, "worker-a");
    worker.register(
      "flaky",
      async () => {
        throw new Error("boom");
      },
      { retry },
    );
    await worker.start();
    await createReleasedTask(network, taskId, "flaky", group);
    network.armed = true;
    network.publish(`workers.${group}`, executeMessage(taskId, 1));

    await expect
      .poll(() => network.releases.length, { timeout: 5_000, interval: 10 })
      .toBe(1);

    expect(network.releases).toHaveLength(1);
    expect(network.releases[0]?.retry).toEqual({
      policyId: retryPolicyId(retry),
      failureClass: "business",
      retryAfter: 0,
    });
    await worker.stop();
  });

  it("commits retry decisions and exhausts at maxAttempts total executions", async () => {
    const network = new ReleaseCaptureNetwork(true);
    const group = "durable-exhaust";
    const taskId = "durable-exhaust-task";
    const retry = new Constant({ maxAttempts: 3, delayMs: 25 });
    const seen: number[] = [];

    const worker = Worker.createLocal(network, group, "worker-a");
    worker.register(
      "alwaysFails",
      async (ctx) => {
        seen.push(ctx.retryAttempt);
        expect(ctx.retryAttemptScope).toBe("run-wide");
        throw new Error("permanent");
      },
      { retry },
    );

    await worker.start();
    await createReleasedTask(network, taskId, "alwaysFails", group);
    network.publish(`workers.${group}`, executeMessage(taskId, 1));

    await new Promise<void>((resolve, reject) => {
      const deadline = Date.now() + 5_000;
      const poll = async (): Promise<void> => {
        const promise = await getPromise(network, taskId);
        if (promise?.state === "rejected") return resolve();
        if (Date.now() > deadline) return reject(new Error("timed out"));
        setTimeout(() => void poll(), 10);
      };
      void poll();
    });

    expect(seen).toEqual([0, 1, 2]);
    const retryReleases = network.releases.filter((release) => release.retry !== undefined);
    expect(retryReleases).toHaveLength(2);
    for (const release of retryReleases) {
      expect(release.retry).toEqual({
        policyId: retryPolicyId(retry),
        failureClass: "business",
        retryAfter: 25,
      });
    }
    expect(worker.retryAttempt(taskId)).toBe(0);
    expect(worker.retryAccountingMode()).toBe("run-wide");
    await worker.stop();
  });

  it("commits retry decisions for generator workflows", async () => {
    const network = new ReleaseCaptureNetwork(true);
    const group = "durable-generator";
    const taskId = "durable-generator-task";
    const seen: number[] = [];
    const worker = Worker.createLocal(network, group, "worker-a");
    worker.register(
      "gen",
      function* (ctx) {
        seen.push(ctx.retryAttempt);
        throw new Error("generator boom");
      },
      { retry: new Constant({ maxAttempts: 2, delayMs: 0 }) },
    );
    await worker.start();
    await createReleasedTask(network, taskId, "gen", group);
    network.publish(`workers.${group}`, executeMessage(taskId, 1));

    await new Promise<void>((resolve, reject) => {
      const deadline = Date.now() + 5_000;
      const poll = async (): Promise<void> => {
        const promise = await getPromise(network, taskId);
        if (promise?.state === "rejected") return resolve();
        if (Date.now() > deadline) return reject(new Error("timed out"));
        setTimeout(() => void poll(), 10);
      };
      void poll();
    });

    expect(seen).toEqual([0, 1]);
    expect(network.releases.filter((release) => release.retry !== undefined)).toHaveLength(1);
    await worker.stop();
  });

  it("continues the retained count in a replacement worker", async () => {
    const network = new ReleaseCaptureNetwork(true);
    const group = "durable-replacement";
    const taskId = "durable-replacement-task";
    const retry = new Constant({ maxAttempts: 3, delayMs: 0 });
    const policyId = retryPolicyId(retry);
    const version = await createReleasedTask(network, taskId, "flaky", group);

    const first = await acquire(network, taskId, version, "worker-a");
    await network.send({
      kind: "task.release",
      head: HEAD,
      data: {
        id: taskId,
        version: first.task.version,
        retry: { policyId, failureClass: "business", retryAfter: 0 },
      },
    });

    const seen: Array<[number, string]> = [];
    const second = Worker.createLocal(network, group, "worker-b");
    second.register(
      "flaky",
      async (ctx) => {
        seen.push([ctx.retryAttempt, ctx.retryAttemptScope]);
        return "done";
      },
      { retry },
    );
    await second.start();
    network.publish(`workers.${group}`, executeMessage(taskId, first.task.version));

    await new Promise<void>((resolve, reject) => {
      const deadline = Date.now() + 5_000;
      const poll = async (): Promise<void> => {
        const promise = await getPromise(network, taskId);
        if (promise?.state === "resolved") return resolve();
        if (Date.now() > deadline) return reject(new Error("timed out"));
        setTimeout(() => void poll(), 10);
      };
      void poll();
    });

    expect(seen).toEqual([[1, "run-wide"]]);
    expect(second.retryAttempt(taskId)).toBe(0);
    await second.stop();
  });

  it("keeps worker-local behavior when the capability is absent", async () => {
    const network = new ReleaseCaptureNetwork(false);
    const group = "worker-local-fallback";
    const taskId = "worker-local-fallback-task";
    const retry = new Constant({ maxAttempts: 2, delayMs: 0 });
    const seen: Array<[number, string]> = [];

    const worker = Worker.createLocal(network, group, "worker-a");
    worker.register(
      "flaky",
      async (ctx) => {
        seen.push([ctx.retryAttempt, ctx.retryAttemptScope]);
        // A budget that never advances would retry forever; end the run so
        // the assertions below report it instead of the process running out
        // of memory.
        if (seen.length > 4) return "unbounded";
        throw new Error("boom");
      },
      { retry },
    );
    await worker.start();
    await createReleasedTask(network, taskId, "flaky", group);
    network.publish(`workers.${group}`, executeMessage(taskId, 1));

    await new Promise<void>((resolve, reject) => {
      const deadline = Date.now() + 5_000;
      const poll = async (): Promise<void> => {
        const promise = await getPromise(network, taskId);
        if (promise?.state === "rejected" || promise?.state === "resolved") {
          return resolve();
        }
        if (Date.now() > deadline) return reject(new Error("timed out"));
        setTimeout(() => void poll(), 10);
      };
      void poll();
    });

    expect(seen).toEqual([
      [0, "worker-local"],
      [1, "worker-local"],
    ]);
    expect(network.releases.slice(1)).toHaveLength(1);
    expect(network.releases[1]?.retry).toBeUndefined();
    expect(worker.retryAccountingMode()).toBe("worker-local");
    await worker.stop();
  });
});

describe("retry policy mismatch", () => {
  it("rejects the run before executing a handler under a different policy", async () => {
    const network = new ReleaseCaptureNetwork(true);
    const group = "mismatch-acquire";
    const taskId = "mismatch-acquire-task";
    const firstRetry = new Constant({ maxAttempts: 3, delayMs: 10 });
    const version = await createReleasedTask(network, taskId, "wf", group);
    const first = await acquire(network, taskId, version, "worker-a");
    await network.send({
      kind: "task.release",
      head: HEAD,
      data: {
        id: taskId,
        version: first.task.version,
        retry: {
          policyId: retryPolicyId(firstRetry),
          failureClass: "business",
          retryAfter: 0,
        },
      },
    });

    let calls = 0;
    const second = Worker.createLocal(network, group, "worker-b");
    second.register(
      "wf",
      async () => {
        calls++;
        return "should not run";
      },
      { retry: new Constant({ maxAttempts: 3, delayMs: 11 }) },
    );
    await second.start();
    network.publish(`workers.${group}`, executeMessage(taskId, first.task.version));

    await new Promise<void>((resolve, reject) => {
      const deadline = Date.now() + 5_000;
      const poll = async (): Promise<void> => {
        const promise = await getPromise(network, taskId);
        if (promise?.state === "rejected") return resolve();
        if (Date.now() > deadline) return reject(new Error("timed out"));
        setTimeout(() => void poll(), 10);
      };
      void poll();
    });

    expect(calls).toBe(0);
    const promise = await getPromise(network, taskId);
    expect(promise?.value.headers?.["workflow:error"]).toBe(RETRY_POLICY_MISMATCH_CODE);
    await second.stop();
  });

  it("turns a release mismatch into a terminal typed rejection", async () => {
    class MismatchReleaseNetwork extends LocalNetwork {
      constructor() {
        super({ retryAccounting: true });
      }

      override async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
        if (env.kind === "task.release") {
          if ((env.data as TaskReleaseData).retry === undefined) {
            return super.send(env);
          }
          const error = Object.assign(new Error("conflict"), {
            status: 409,
            response: {
              data: {
                code: RETRY_POLICY_MISMATCH_CODE,
                expectedPolicyId: "policy-a",
                providedPolicyId: "policy-b",
              },
            },
          });
          throw error;
        }
        return super.send(env);
      }
    }

    const network = new MismatchReleaseNetwork();
    const group = "mismatch-release";
    const taskId = "mismatch-release-task";
    const worker = Worker.createLocal(network, group, "worker-a");
    worker.register(
      "wf",
      async () => {
        throw new Error("boom");
      },
      { retry: new Constant({ maxAttempts: 3, delayMs: 0 }) },
    );
    await worker.start();
    await createReleasedTask(network, taskId, "wf", group);
    network.publish(`workers.${group}`, executeMessage(taskId, 1));

    await new Promise<void>((resolve, reject) => {
      const deadline = Date.now() + 5_000;
      const poll = async (): Promise<void> => {
        const promise = await getPromise(network, taskId);
        if (promise?.state === "rejected") return resolve();
        if (Date.now() > deadline) return reject(new Error("timed out"));
        setTimeout(() => void poll(), 10);
      };
      void poll();
    });

    const promise = await getPromise(network, taskId);
    expect(promise?.value.headers?.["workflow:error"]).toBe(RETRY_POLICY_MISMATCH_CODE);
    expect(promise?.value.headers?.["error"]).toContain("policy-a");
    await worker.stop();
  });
});

describe("retry accounting capability", () => {
  it("uses the engine capability name", () => {
    expect(RETRY_ACCOUNTING_CAPABILITY).toBe("task.retry_accounting.v1");
  });
});
