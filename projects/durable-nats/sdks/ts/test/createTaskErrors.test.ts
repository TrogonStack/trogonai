import { describe, it, expect } from "vitest";
import { Context } from "../src/context.js";
import { LocalNetwork } from "../src/network.js";
import { defaultCodec } from "../src/codec.js";
import { FunctionRegistry } from "../src/registry.js";
import { runCoroutine, sendTaskSuspend } from "../src/coroutine.js";
import type { Effect } from "../src/coroutine.js";
import { InfrastructureError, LeaseLostError, NetworkError, TaskCreateError, isInfrastructureError, isReleasable } from "../src/errors.js";
import type { RequestEnvelope, ResponseEnvelope } from "../src/wire.js";

class FailingTaskCreate extends LocalNetwork {
  constructor(private readonly failure: () => Error) {
    super();
  }

  override async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    if (env.kind === "task.create") throw this.failure();
    return super.send<D, R>(env);
  }
}

function statusError(status: number): Error {
  return Object.assign(new Error(`status ${status}`), { response: { head: { status } } });
}

async function runDetached(network: LocalNetwork) {
  const parentId = "create-task-parent";
  await network.send({
    kind: "promise.create",
    head: { corrId: "", version: "" },
    data: { id: parentId, timeoutAt: Date.now() + 60_000, param: {}, tags: {} },
  });
  const registry = new FunctionRegistry();
  const ctx = new Context({
    corrId: parentId,
    attempt: 0,
    network,
    codec: defaultCodec,
    pid: "test-pid",
    ttl: 30_000,
    group: "test",
    registry,
  });
  function* parentFn(c: Context): Generator<Effect, string, unknown> {
    yield* c.detached("remoteChild");
    return "parent-done";
  }
  return runCoroutine(parentId, parentFn(ctx), {
    network,
    codec: defaultCodec,
    pid: "test-pid",
    ttl: 30_000,
    group: "test",
    registry,
    preload: [],
  });
}

describe("task creation errors", () => {
  it("classifies server and network failures as infrastructure", () => {
    expect(isInfrastructureError(new NetworkError("connection reset"))).toBe(true);
    expect(isInfrastructureError(statusError(0))).toBe(true);
    expect(isInfrastructureError(statusError(500))).toBe(true);
    expect(isInfrastructureError(statusError(503))).toBe(true);
    expect(isInfrastructureError(statusError(409))).toBe(false);
    expect(isInfrastructureError(statusError(422))).toBe(false);
  });

  it("does not classify engine bugs as infrastructure", () => {
    expect(isInfrastructureError(new TypeError("x is not a function"))).toBe(false);
    expect(isInfrastructureError(new Error("boom"))).toBe(false);
    expect(isInfrastructureError(undefined)).toBe(false);
  });

  it("releases the task when a network failure hits task.create", async () => {
    const err = await runDetached(new FailingTaskCreate(() => new NetworkError("timeout"))).catch((e) => e);
    expect(err).toBeInstanceOf(TaskCreateError);
    expect(isReleasable(err)).toBe(true);
  });

  it("releases the task when the server fails task.create", async () => {
    const err = await runDetached(new FailingTaskCreate(() => statusError(503))).catch((e) => e);
    expect(err).toBeInstanceOf(TaskCreateError);
  });

  it("treats a 409 conflict as an existing task", async () => {
    const result = await runDetached(new FailingTaskCreate(() => statusError(409)));
    expect(result.type).toBe("done");
  });

  it("propagates a plain error from task.create instead of releasing", async () => {
    const err = await runDetached(new FailingTaskCreate(() => new TypeError("bug"))).catch((e) => e);
    expect(err).toBeInstanceOf(TypeError);
    expect(isReleasable(err)).toBe(false);
  });

  it("propagates other rejections instead of proceeding", async () => {
    const err = await runDetached(new FailingTaskCreate(() => statusError(422))).catch((e) => e);
    expect(err).not.toBeInstanceOf(TaskCreateError);
    expect(err).toBeInstanceOf(Error);
  });
});

class FailingSuspend extends LocalNetwork {
  constructor(private readonly failure: () => Error) {
    super();
  }

  override async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    if (env.kind === "task.suspend") throw this.failure();
    return super.send<D, R>(env);
  }
}

describe("task suspend errors", () => {
  const suspend = (failure: () => Error) => sendTaskSuspend("t", 1, ["p"], new FailingSuspend(failure));

  it("raises a releasable error on a network failure", async () => {
    const err = await suspend(() => new NetworkError("down")).catch((e) => e);
    expect(err).toBeInstanceOf(InfrastructureError);
    expect(isReleasable(err)).toBe(true);
  });

  it("raises a releasable error on a server failure", async () => {
    const err = await suspend(() => statusError(503)).catch((e) => e);
    expect(err).toBeInstanceOf(InfrastructureError);
  });

  it("raises a lost-lease error when another worker owns the task", async () => {
    const err = await suspend(() => statusError(409)).catch((e) => e);
    expect(err).toBeInstanceOf(LeaseLostError);
  });

  it("stops quietly when the task is gone", async () => {
    await expect(suspend(() => statusError(404))).resolves.toEqual({ shouldResume: false });
  });

  it("propagates other rejections", async () => {
    const err = await suspend(() => statusError(422)).catch((e) => e);
    expect(err).not.toBeInstanceOf(InfrastructureError);
    expect(err).toBeInstanceOf(Error);
  });
});
