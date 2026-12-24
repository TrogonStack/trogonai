import { afterAll, beforeAll, beforeEach, describe, expect, it } from "vitest";
import { randomUUID } from "node:crypto";
import {
  NatsNetwork,
  PromiseNamespace,
  Worker,
  defaultCodec,
  retryPolicyId,
  workerSubject,
  type Task,
} from "../src/index.js";
import { Constant } from "../src/retry.js";
import { createLiveRun } from "./helpers/liveHarness.ts";

const E2E = process.env["DURABLE_NATS_E2E"] === "1";
const encoder = new TextEncoder();

describe.skipIf(!E2E)("retry replacement e2e", () => {
  const live = createLiveRun();
  let control: NatsNetwork | undefined;
  let first: Worker | undefined;
  let second: Worker | undefined;
  let releaseBlockedHandler: (() => void) | undefined;
  let natsUrl = "";

  beforeAll(async () => {
    const engine = await live.start();
    if (!engine) return;
    natsUrl = engine.natsUrl;
  }, 120_000);

  beforeEach((context) => live.skipIfUnavailable(context));

  afterAll(async () => {
    releaseBlockedHandler?.();
    await first?.stop({ timeoutMs: 100 }).catch(() => undefined);
    await second?.stop().catch(() => undefined);
    await control?.close();
    await live.close();
  }, 60_000);

  async function getTask(taskId: string): Promise<Task> {
    const response = await control!.send<{ id: string }, { task: Task }>({
      kind: "task.get",
      head: { corrId: "", version: "" },
      data: { id: taskId },
    });
    return response.data.task;
  }

  async function createTargetedPromise(
    group: string,
    taskId: string,
    functionName: string,
  ): Promise<void> {
    const promises = new PromiseNamespace(control!, defaultCodec);
    await promises.create(taskId, {
      timeoutAt: Date.now() + 60_000,
      param: [],
      tags: {
        "workflow:target": `nats://${workerSubject(group)}`,
        "workflow:fn": functionName,
      },
    });
  }

  async function publishExecute(
    group: string,
    taskId: string,
    version: number,
  ): Promise<void> {
    const message = {
      kind: "execute",
      head: { serverUrl: "" },
      data: { task: { id: taskId, version } },
    };
    await control!.publish(workerSubject(group), encoder.encode(JSON.stringify(message)));
  }

  it("continues the run-wide budget after replacement and exhausts at maxAttempts", async () => {
    const group = `retry-replacement-${randomUUID()}`;
    const taskId = `retry-replacement-${randomUUID()}`;
    const retry = new Constant({ maxAttempts: 3, delayMs: 3_000 });
    const seenOne: Array<[number, string]> = [];
    const seenTwo: Array<[number, string]> = [];
    control = await NatsNetwork.connect({ url: natsUrl }, group);

    first = await Worker.connect({
      url: natsUrl,
      group,
      pid: "retry-worker-one",
      ttl: 1_000,
      origin: group,
    });
    first.register(
      "flaky",
      async (ctx) => {
        seenOne.push([ctx.retryAttempt, ctx.retryAttemptScope]);
        throw new Error("application failure");
      },
      { retry },
    );
    await first.start();
    await createTargetedPromise(group, taskId, "flaky");

    await expect
      .poll(async () => (await getTask(taskId)).attemptCount, {
        timeout: 15_000,
        interval: 25,
      })
      .toBe(1);
    await first.stop({ timeoutMs: 500 });

    second = await Worker.connect({
      url: natsUrl,
      group,
      pid: "retry-worker-two",
      ttl: 1_000,
      origin: group,
    });
    second.register(
      "flaky",
      async (ctx) => {
        seenTwo.push([ctx.retryAttempt, ctx.retryAttemptScope]);
        throw new Error("application failure");
      },
      { retry },
    );
    await second.start();

    const promises = new PromiseNamespace(control, defaultCodec);
    await expect
      .poll(async () => (await promises.get(taskId)).state, {
        timeout: 30_000,
        interval: 100,
      })
      .toBe("rejected");

    expect(seenOne).toEqual([[0, "run-wide"]]);
    expect(seenTwo).toEqual([
      [1, "run-wide"],
      [2, "run-wide"],
    ]);
    expect(seenOne.length + seenTwo.length).toBe(3);

    const task = await getTask(taskId);
    expect(task.attemptCount).toBe(2);
    expect(task.policyId).toBe(retryPolicyId(retry));
    expect(task.failureClass).toBe("business");
    expect(first.retryAttempt(taskId)).toBe(1);
    expect(second.retryAttempt(taskId)).toBe(0);
    const root = await promises.get(taskId);
    expect(root.value.headers?.["error"]).toContain("application failure");
  }, 60_000);

  it("does not consume the retry budget when a lease is lost", async () => {
    const group = `retry-lease-${randomUUID()}`;
    const taskId = `retry-lease-${randomUUID()}`;
    const retry = new Constant({ maxAttempts: 2, delayMs: 0 });
    const seen: number[] = [];
    control = await NatsNetwork.connect({ url: natsUrl }, group);

    let entered!: () => void;
    const enteredOnce = new Promise<void>((resolve) => {
      entered = resolve;
    });
    const blocked = new Promise<void>((resolve) => {
      releaseBlockedHandler = resolve;
    });

    first = await Worker.connect({
      url: natsUrl,
      group,
      pid: "retry-lease-worker-one",
      ttl: 1_000,
      origin: group,
    });
    first.register(
      "slow",
      async () => {
        entered();
        await blocked;
        throw new Error("late failure");
      },
      { retry },
    );
    await first.start();
    await createTargetedPromise(group, taskId, "slow");

    await expect
      .poll(() => enteredOnce.then(() => true), { timeout: 15_000, interval: 25 })
      .toBe(true);
    await first.stop({ timeoutMs: 100 });
    releaseBlockedHandler?.();

    await expect
      .poll(async () => (await getTask(taskId)).state, {
        timeout: 15_000,
        interval: 50,
      })
      .toBe("pending");
    const pending = await getTask(taskId);
    expect(pending.attemptCount).toBeUndefined();

    second = await Worker.connect({
      url: natsUrl,
      group,
      pid: "retry-lease-worker-two",
      ttl: 1_000,
      origin: group,
    });
    second.register(
      "slow",
      async (ctx) => {
        seen.push(ctx.retryAttempt);
        return "done";
      },
      { retry },
    );
    await second.start();
    await publishExecute(group, taskId, pending.version);

    const promises = new PromiseNamespace(control, defaultCodec);
    await expect
      .poll(async () => (await promises.get(taskId)).state, {
        timeout: 15_000,
        interval: 100,
      })
      .toBe("resolved");

    expect(seen).toEqual([0]);
    const task = await getTask(taskId);
    expect(task.attemptCount).toBeUndefined();
    expect(defaultCodec.decode((await promises.get(taskId)).value)).toBe("done");
  }, 60_000);
});
