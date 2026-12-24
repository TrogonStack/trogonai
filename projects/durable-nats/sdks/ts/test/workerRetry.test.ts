/**
 * workerRetry.test.ts
 *
 * Verifies the worker-side retry release loop:
 *  - Attempt counts are tracked in-process across server re-deliveries.
 *  - On retriable error AND attempts < max: task.release + return.
 *  - On exhausted attempts: task.fulfill with rejected state.
 *
 * Uses LocalNetwork; no Docker required.
 */

import { describe, it, expect } from "vitest";
import { LocalNetwork } from "../src/network.js";
import { Worker } from "../src/worker.js";
import { defaultCodec } from "../src/codec.js";
import { Constant } from "../src/retry.js";
import type { RequestEnvelope, PromiseCreateData, TaskCreateData } from "../src/wire.js";

const te = new TextEncoder();

/** Serialize an execute message for the given task id+version. */
function makeExecuteMsg(taskId: string, version: number): Uint8Array {
  const msg = {
    kind: "execute",
    head: { serverUrl: "" },
    data: { task: { id: taskId, version } },
  };
  return te.encode(JSON.stringify(msg));
}

/** Create a promise and a task in the local network, acquire the task, then
 *  release it back to pending so the worker can acquire it. */
async function setupTask(
  network: LocalNetwork,
  taskId: string,
  fnName: string,
  pid: string,
  group: string,
): Promise<void> {
  const target = `workers.${group}`;

  // Create the promise.
  const createPromiseReq: RequestEnvelope<PromiseCreateData> = {
    kind: "promise.create",
    head: { corrId: "", version: "" },
    data: {
      id: taskId,
      timeoutAt: Date.now() + 60_000,
      param: defaultCodec.encode([]),
      tags: {
        "workflow:fn": fnName,
        "workflow:target": target,
      },
    },
  };
  await network.send(createPromiseReq);

  // Create the task via task.create.
  // The action must be a full request envelope matching the server wire protocol.
  const createTaskReq: RequestEnvelope<TaskCreateData> = {
    kind: "task.create",
    head: { corrId: "", version: "" },
    data: {
      pid,
      ttl: 30_000,
      action: {
        kind: "promise.create",
        head: { corrId: "", version: "" },
        data: {
          id: taskId,
          timeoutAt: Date.now() + 60_000,
          param: defaultCodec.encode([]),
          tags: {
            "workflow:fn": fnName,
            "workflow:target": target,
          },
        },
      },
    },
  };
  const resp = await network.send<TaskCreateData, { task: { version: number } }>(createTaskReq);

  // The LocalNetwork's task.create acquires the task immediately (version=1).
  // We need to release it back to pending so the worker can acquire it fresh.
  await network.send({
    kind: "task.release",
    head: { corrId: "", version: "" },
    data: { id: taskId, version: resp.data.task.version },
  });
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

describe("worker-side retry release loop", () => {
  it("tracks attempt counts and exhausts retries via re-deliveries", async () => {
    const network = new LocalNetwork();
    const pid = "retry-test-pid";
    const taskId = "retry-task-1";
    const fnName = "flaky3";

    let callCount = 0;

    const worker = Worker.createLocal(network, "test-retry", pid, {
      ttl: 2_000,
    });

    // Register a function that fails the first 2 times, succeeds on 3rd.
    worker.register(fnName, async () => {
      callCount++;
      if (callCount < 3) {
        throw new Error(`attempt ${callCount} failed`);
      }
      return "success";
    }, {
      retry: new Constant({ maxAttempts: 3, delayMs: 0 }),
    });

    await worker.start();

    await setupTask(network, taskId, fnName, pid, "test-retry");

    // LocalNetwork auto-dispatches an execute on every task.release, so the
    // worker re-acquires automatically after each retriable error. We only
    // need to send the very first execute message (version=1, pending).
    network.publish(`workers.test-retry`, makeExecuteMsg(taskId, 1));

    // Allow the worker to process all 3 attempts via auto-redelivery.
    await sleep(500);

    expect(callCount).toBe(3);

    // The promise should now be resolved.
    const resp = await network.send<{ id: string }, { promise: { state: string } }>({
      kind: "promise.get",
      head: { corrId: "", version: "" },
      data: { id: taskId },
    });
    expect(resp.data.promise.state).toBe("resolved");

    await worker.stop();
  }, 10_000);

  it("does not charge infrastructure version bumps as application attempts", async () => {
    const network = new LocalNetwork();
    const pid = "retry-handoff-pid";
    const taskId = "retry-handoff-1";
    const fnName = "handoffAttempt";

    const worker = Worker.createLocal(network, "test-retry-handoff", pid, {
      ttl: 2_000,
    });
    worker.register(
      fnName,
      async (ctx) => (ctx as { attempt: number }).attempt,
      { retry: new Constant({ maxAttempts: 1, delayMs: 0 }) },
    );

    await setupTask(network, taskId, fnName, pid, "test-retry-handoff");

    // Lease replacement increments task.version without recording an
    // application failure. Build two such handoffs before the worker starts.
    for (const version of [1, 2]) {
      const acquired = await network.send<
        { id: string; version: number; pid: string; ttl: number },
        { task: { version: number } }
      >({
        kind: "task.acquire",
        head: { corrId: "", version: "" },
        data: { id: taskId, version, pid: "handoff-owner", ttl: 2_000 },
      });
      await network.send({
        kind: "task.release",
        head: { corrId: "", version: "" },
        data: { id: taskId, version: acquired.data.task.version },
      });
    }

    await worker.start();
    network.publish(`workers.test-retry-handoff`, makeExecuteMsg(taskId, 3));
    await sleep(200);

    const response = await network.send<
      { id: string },
      { promise: { value: { headers?: Record<string, string>; data?: string } } }
    >({
      kind: "promise.get",
      head: { corrId: "", version: "" },
      data: { id: taskId },
    });
    expect(defaultCodec.decode(response.data.promise.value)).toBe(0);

    await worker.stop();
  }, 10_000);

  it("rejects the promise after exhausting all retry attempts", async () => {
    const network = new LocalNetwork();
    const pid = "retry-exhaust-pid";
    const taskId = "retry-exhaust-1";
    const fnName = "alwaysFails";

    let callCount = 0;

    const worker = Worker.createLocal(network, "test-retry-exhaust", pid, {
      ttl: 2_000,
    });

    // Register a function that always fails; max 2 attempts.
    worker.register(fnName, async () => {
      callCount++;
      throw new Error("always fails");
    }, {
      retry: new Constant({ maxAttempts: 2, delayMs: 0 }),
    });

    await worker.start();
    await setupTask(network, taskId, fnName, pid, "test-retry-exhaust");

    // Single seed execute; auto-redelivery handles the rest.
    network.publish(`workers.test-retry-exhaust`, makeExecuteMsg(taskId, 1));
    await sleep(400);
    expect(callCount).toBe(2);

    // Promise should be rejected.
    const resp = await network.send<{ id: string }, { promise: { state: string } }>({
      kind: "promise.get",
      head: { corrId: "", version: "" },
      data: { id: taskId },
    });
    expect(resp.data.promise.state).toBe("rejected");

    await worker.stop();
  }, 10_000);
});

describe("worker-side retry backoff", () => {
  async function runFailingTwice(
    build: (record: () => void) => (...args: unknown[]) => unknown,
    suffix: string,
  ): Promise<number[]> {
    const network = new LocalNetwork();
    const group = `test-retry-delay-${suffix}`;
    const pid = `retry-delay-pid-${suffix}`;
    const taskId = `retry-delay-${suffix}`;
    const fnName = `alwaysFails-${suffix}`;
    const calls: number[] = [];

    const worker = Worker.createLocal(network, group, pid, { ttl: 2_000 });
    worker.register(fnName, build(() => calls.push(Date.now())) as never, {
      retry: new Constant({ maxAttempts: 2, delayMs: 300 }),
    });
    await worker.start();
    await setupTask(network, taskId, fnName, pid, group);

    network.publish(`workers.${group}`, makeExecuteMsg(taskId, 1));
    await sleep(800);
    await worker.stop();
    return calls;
  }

  it("waits the policy delay before releasing a failed plain async task", async () => {
    const calls = await runFailingTwice((record) => async () => {
      record();
      throw new Error("fails");
    }, "plain");
    expect(calls).toHaveLength(2);
    expect(calls[1]! - calls[0]!).toBeGreaterThanOrEqual(280);
  }, 10_000);

  it("waits the policy delay before releasing a failed generator task", async () => {
    const calls = await runFailingTwice(
      (record) =>
        function* () {
          record();
          throw new Error("fails");
        },
      "generator",
    );
    expect(calls).toHaveLength(2);
    expect(calls[1]! - calls[0]!).toBeGreaterThanOrEqual(280);
  }, 10_000);
});
