import { describe, it, expect, vi } from "vitest";
import { LocalNetwork } from "../src/network.js";
import type { Network } from "../src/network.js";
import { Worker } from "../src/worker.js";
import { defaultCodec } from "../src/codec.js";
import { Constant } from "../src/retry.js";
import { LeaseLostError, isInfrastructureError } from "../src/errors.js";
import { sendTaskSuspend } from "../src/coroutine.js";
import type { RequestEnvelope, ResponseEnvelope } from "../src/wire.js";

const te = new TextEncoder();

function executeMsg(taskId: string, version: number): Uint8Array {
  return te.encode(
    JSON.stringify({ kind: "execute", head: { serverUrl: "" }, data: { task: { id: taskId, version } } }),
  );
}

function conflict(): Error {
  return Object.assign(new Error("status 409: conflict"), { status: 409 });
}

class LostLeaseNetwork implements Network {
  readonly sent: string[] = [];
  constructor(
    private readonly inner: LocalNetwork,
    private readonly lostKind: string,
  ) {}
  async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    this.sent.push(env.kind);
    if (env.kind === this.lostKind) throw conflict();
    return this.inner.send<D, R>(env);
  }
  subscribe(subject: string, cb: (raw: Uint8Array) => void): Promise<() => void> {
    return this.inner.subscribe(subject, cb);
  }
  publish(subject: string, data: Uint8Array): Promise<void> {
    return this.inner.publish(subject, data);
  }
  close(): Promise<void> {
    return this.inner.close();
  }
}

class LoseNextAcquireNetwork implements Network {
  armOnRelease = false;
  private loseNextAcquire = false;

  constructor(private readonly inner: LocalNetwork) {}

  async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    if (env.kind === "task.acquire" && this.loseNextAcquire) {
      this.loseNextAcquire = false;
      throw conflict();
    }
    const response = await this.inner.send<D, R>(env);
    if (env.kind === "task.release" && this.armOnRelease) {
      this.loseNextAcquire = true;
    }
    return response;
  }

  subscribe(subject: string, cb: (raw: Uint8Array) => void): Promise<() => void> {
    return this.inner.subscribe(subject, cb);
  }
  publish(subject: string, data: Uint8Array): Promise<void> {
    return this.inner.publish(subject, data);
  }
  close(): Promise<void> {
    return this.inner.close();
  }
}

async function seed(inner: LocalNetwork, taskId: string, fnName: string, group: string, pid: string) {
  const action = {
    kind: "promise.create",
    head: { corrId: "", version: "" },
    data: {
      id: taskId,
      timeoutAt: Date.now() + 60_000,
      param: defaultCodec.encode([]),
      tags: { "workflow:fn": fnName, "workflow:target": `workers.${group}` },
    },
  };
  const resp = await inner.send<unknown, { task: { version: number } }>({
    kind: "task.create",
    head: { corrId: "", version: "" },
    data: { pid, ttl: 30_000, action },
  });
  await inner.send({
    kind: "task.release",
    head: { corrId: "", version: "" },
    data: { id: taskId, version: resp.data.task.version },
  });
}

const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));

describe("lost lease", () => {
  it("carries the task id and version and stays an application error", () => {
    const err = new LeaseLostError("t1", 3);
    expect(err.taskId).toBe("t1");
    expect(err.version).toBe(3);
    expect(isInfrastructureError(conflict())).toBe(false);
  });

  it("suspend with a 409 reply raises LeaseLostError", async () => {
    const net = new LostLeaseNetwork(new LocalNetwork(), "task.suspend");
    await expect(sendTaskSuspend("t1", 2, ["p"], net)).rejects.toMatchObject({
      name: "LeaseLostError",
      taskId: "t1",
      version: 2,
    });
  });

  it("drops a plain task whose release hits a 409 without logging an error or spending a retry", async () => {
    const inner = new LocalNetwork();
    const net = new LostLeaseNetwork(inner, "task.release");
    const errors = vi.spyOn(console, "error").mockImplementation(() => {});
    let calls = 0;
    const worker = Worker.createLocal(net, "g-release", "pid", { ttl: 2_000 });
    worker.register(
      "flaky",
      async () => {
        calls++;
        throw new Error("boom");
      },
      { retry: new Constant({ maxAttempts: 3, delayMs: 0 }) },
    );
    await worker.start();
    await seed(inner, "t-release", "flaky", "g-release", "pid");
    net.sent.length = 0;
    inner.publish("workers.g-release", executeMsg("t-release", 1));
    await wait(300);
    expect(calls).toBe(1);
    expect(errors).not.toHaveBeenCalled();
    expect((worker as unknown as { attemptCounts: Map<string, number> }).attemptCounts.has("t-release")).toBe(false);
    await worker.stop();
    errors.mockRestore();
  });

  it("clears local retry state when acquisition is lost to another worker", async () => {
    const inner = new LocalNetwork();
    const net = new LoseNextAcquireNetwork(inner);
    const worker = Worker.createLocal(net, "g-acquire", "pid", { ttl: 2_000 });
    worker.register(
      "flaky",
      async () => {
        throw new Error("boom");
      },
      { retry: new Constant({ maxAttempts: 3, delayMs: 0 }) },
    );
    await worker.start();
    await seed(inner, "t-acquire", "flaky", "g-acquire", "pid");
    net.armOnRelease = true;
    inner.publish("workers.g-acquire", executeMsg("t-acquire", 1));
    await wait(300);
    expect((worker as unknown as { attemptCounts: Map<string, number> }).attemptCounts.has("t-acquire")).toBe(false);
    await worker.stop();
  });

  it("drops a task whose fulfill hits a 409 without logging an error", async () => {
    const inner = new LocalNetwork();
    const net = new LostLeaseNetwork(inner, "task.fulfill");
    const errors = vi.spyOn(console, "error").mockImplementation(() => {});
    const worker = Worker.createLocal(net, "g-fulfill", "pid", { ttl: 2_000 });
    worker.register("ok", async () => "done");
    await worker.start();
    await seed(inner, "t-fulfill", "ok", "g-fulfill", "pid");
    inner.publish("workers.g-fulfill", executeMsg("t-fulfill", 1));
    await wait(300);
    expect(net.sent).toContain("task.fulfill");
    expect(errors).not.toHaveBeenCalled();
    await worker.stop();
    errors.mockRestore();
  });
});
