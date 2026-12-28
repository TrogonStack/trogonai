import { describe, it, expect } from "vitest";
import { LocalNetwork } from "../src/network.js";
import { sendTaskSuspend } from "../src/coroutine.js";
import { InfrastructureError, LeaseLostError, NetworkError, isInfrastructureError, isReleasable } from "../src/errors.js";
import type { RequestEnvelope, ResponseEnvelope } from "../src/wire.js";

function statusError(status: number): Error {
  return Object.assign(new Error(`status ${status}`), { response: { head: { status } } });
}

describe("infrastructure error classification", () => {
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
