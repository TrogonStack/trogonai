import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { Client } from "../src/client.js";
import { defaultCodec } from "../src/codec.js";
import { Context } from "../src/context.js";
import type { Effect } from "../src/coroutine.js";
import { defineWorkflow } from "../src/definition.js";
import { FunctionRegistry } from "../src/registry.js";
import { isVersionMismatch } from "../src/errors.js";
import {
  LocalNetwork,
  NatsNetwork,
  versionedQueueGroup,
  versionedWorkerSubject,
  workerSubject,
  type Network,
  type NetworkRequestOptions,
  type NetworkSubscribeOptions,
} from "../src/network.js";
import { Worker } from "../src/worker.js";
import {
  VERSION,
  type RequestEnvelope,
  type ResponseEnvelope,
} from "../src/wire.js";

const HEAD = { corrId: "", version: "" };
const te = new TextEncoder();

function executeMessage(taskId: string, version: number): Uint8Array {
  return te.encode(JSON.stringify({
    kind: "execute",
    head: { serverUrl: "" },
    data: { task: { id: taskId, version } },
  }));
}

class RecordingNetwork implements Network {
  readonly sent: RequestEnvelope[] = [];
  readonly subscriptions: Array<{ subject: string; queueGroup?: string }> = [];

  constructor(readonly inner: LocalNetwork = new LocalNetwork()) {}

  async send<D, R>(
    env: RequestEnvelope<D>,
    _options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>> {
    this.sent.push(env as RequestEnvelope);
    return this.inner.send<D, R>(env);
  }

  async subscribe(
    subject: string,
    cb: (raw: Uint8Array) => void,
    options?: NetworkSubscribeOptions,
  ): Promise<() => void> {
    this.subscriptions.push({
      subject,
      ...(options?.queueGroup !== undefined ? { queueGroup: options.queueGroup } : {}),
    });
    return this.inner.subscribe(subject, cb, options);
  }

  publish(subject: string, data: Uint8Array): Promise<void> {
    return this.inner.publish(subject, data);
  }

  now(): number {
    return this.inner.now();
  }

  close(): Promise<void> {
    return this.inner.close();
  }
}

function createTask(network: Network, id: string, tags: Record<string, string>) {
  const action = {
    kind: "promise.create",
    head: HEAD,
    data: {
      id,
      timeoutAt: Date.now() + 60_000,
      param: defaultCodec.encode([]),
      tags,
    },
  };
  return network.send<unknown, { task: { version: number } }>({
    kind: "task.create",
    head: HEAD,
    data: { pid: "pid", ttl: 30_000, action },
  });
}

async function createReleasedTask(
  network: Network,
  id: string,
  functionName: string,
  target: string,
  version?: string,
): Promise<void> {
  const response = await createTask(network, id, {
    "workflow:fn": functionName,
    "workflow:target": target,
    ...(version !== undefined ? { "workflow:fn-version": version } : {}),
  });
  await network.send({
    kind: "task.release",
    head: HEAD,
    data: { id, version: response.data.task.version },
  });
}

async function acquireDeclaration(
  worker: Worker,
  network: RecordingNetwork,
  id: string,
): Promise<unknown> {
  const acquire = (
    worker as unknown as {
      acquireTask(taskId: string, version: number): Promise<unknown>;
    }
  ).acquireTask(id, 0);
  await acquire.catch(() => undefined);
  const sent = network.sent.find((env) => env.kind === "task.acquire");
  return (sent?.data as { declaration?: unknown } | undefined)?.declaration;
}

function startWorker(
  network: Network,
  group: string,
  register: (worker: Worker) => void,
): Worker {
  const worker = Worker.createLocal(network, group, "pid");
  register(worker);
  return worker;
}

beforeEach(() => {
  vi.spyOn(console, "warn").mockImplementation(() => undefined);
  vi.spyOn(console, "debug").mockImplementation(() => undefined);
});

afterEach(() => {
  vi.restoreAllMocks();
});

describe("function version registration", () => {
  it("accepts the token alphabet and rejects malformed versions at registration", () => {
    const worker = Worker.createLocal(new LocalNetwork(), "validation", "pid");
    const fn = (): string => "ok";
    for (const version of ["v1", "A_z-09", "0", "v".repeat(64)]) {
      expect(() => worker.register(`fn-${version}`, fn, { version })).not.toThrow();
    }
    for (const version of ["", "has.dot", "has space", "white\nspace", "v".repeat(65)]) {
      expect(() => worker.register("bad", fn, { version })).toThrow(
        /function version must match/,
      );
    }
    expect(() => worker.register("bad", fn, {
      version: 123 as unknown as string,
    })).toThrow(/function version must match/);
  });

  it("registers the same function name for legacy and for several versions", () => {
    const worker = Worker.createLocal(new LocalNetwork(), "multi", "pid");
    const fn = (): string => "ok";
    worker.register("work", fn);
    worker.register("work", fn, { version: "v1" });
    worker.register("work", fn, { version: "v2" });
    const registry = (
      worker as unknown as { registry: FunctionRegistry }
    ).registry;
    expect(registry.get("work")?.version).toBeUndefined();
    expect(registry.get("work", "v1")?.version).toBe("v1");
    expect(registry.get("work", "v2")?.version).toBe("v2");
  });

  it("rejects registration after the worker starts", async () => {
    const worker = startWorker(new RecordingNetwork(), "after-start", (target) => {
      target.register("work", () => "ok");
    });
    await worker.start();
    expect(() => worker.register("late", () => "ok")).toThrow(/after the worker has started/);
    await worker.stop();
  });
});

describe("function version subscriptions and declaration", () => {
  it("subscribes a version-only worker to versioned subjects and queue groups", async () => {
    const network = new RecordingNetwork();
    const worker = startWorker(network, "orders", (target) => {
      target.register("charge", () => "ok", { version: "v2" });
      target.register("refund", () => "ok", { version: "v1" });
    });
    await worker.start();

    expect(worker.subscriptionSubjectsForTest()).toEqual([
      {
        subject: versionedWorkerSubject("orders", "v2"),
        queueGroup: versionedQueueGroup("charge", "v2"),
      },
      {
        subject: versionedWorkerSubject("orders", "v1"),
        queueGroup: versionedQueueGroup("refund", "v1"),
      },
    ]);
    expect(network.subscriptions).toEqual([
      {
        subject: versionedWorkerSubject("orders", "v2"),
        queueGroup: versionedQueueGroup("charge", "v2"),
      },
      {
        subject: versionedWorkerSubject("orders", "v1"),
        queueGroup: versionedQueueGroup("refund", "v1"),
      },
    ]);
    expect(network.subscriptions.some((entry) => entry.subject === "workers.orders")).toBe(false);
    await worker.stop();
  });

  it("keeps the legacy subscription as today and adds versioned ones for a mixed worker", async () => {
    const network = new RecordingNetwork();
    const worker = startWorker(network, "mixed", (target) => {
      target.register("legacy", () => "ok");
      target.register("versioned", () => "ok", { version: "v1" });
    });
    await worker.start();

    expect(worker.subscriptionSubjectsForTest()).toEqual([
      { subject: "workers.mixed" },
      {
        subject: versionedWorkerSubject("mixed", "v1"),
        queueGroup: versionedQueueGroup("versioned", "v1"),
      },
    ]);
    await worker.stop();
  });

  it("derives the versioned subject from the bounded worker subject", async () => {
    const group = "g".repeat(1025);
    const network = new RecordingNetwork();
    const worker = startWorker(network, group, (target) => {
      target.register("work", () => "ok", { version: "v2" });
    });
    await worker.start();

    const [subscription] = worker.subscriptionSubjectsForTest();
    expect(subscription?.subject).toBe(`${versionedWorkerSubject(group, "v2")}`);
    expect(subscription?.subject.startsWith("workers.w1=")).toBe(true);
    expect(subscription?.queueGroup).toBe("work.v2");
    await worker.stop();
  });

  it("omits the declaration for a legacy-only worker", async () => {
    const network = new RecordingNetwork();
    const worker = startWorker(network, "legacy-only", (target) => {
      target.register("work", () => "ok");
    });
    await worker.start();
    expect(await acquireDeclaration(worker, network, "t")).toBeUndefined();
    await worker.stop();
  });

  it("declares versioned pairs and legacy pairs for a mixed worker", async () => {
    const network = new RecordingNetwork();
    const worker = startWorker(network, "mixed-decl", (target) => {
      target.register("legacy", () => "ok");
      target.register("versioned", () => "ok", { version: "v1" });
    });
    await worker.start();
    expect(await acquireDeclaration(worker, network, "t")).toEqual([
      { function: "legacy" },
      { function: "versioned", version: "v1" },
    ]);
    await worker.stop();
  });

  it("fails start when the declaration exceeds 256 pairs", async () => {
    const network = new RecordingNetwork();
    const worker = Worker.createLocal(network, "bounded", "pid");
    for (let index = 0; index <= 256; index++) {
      worker.register(`fn-${index}`, () => "ok", { version: "v1" });
    }
    await expect(worker.start()).rejects.toThrow(/exceeds 256 pairs/);
  });

  it("sends one announce after the versioned subscriptions are ready", async () => {
    const network = new RecordingNetwork();
    const events: string[] = [];
    const inner = network.inner;
    const originalSubscribe = network.subscribe.bind(network);
    network.subscribe = async (subject, cb, options) => {
      events.push(`subscribe:${subject}`);
      return originalSubscribe(subject, cb, options);
    };
    const originalSend = network.send.bind(network);
    network.send = async <D, R>(
      env: RequestEnvelope<D>,
      options?: NetworkRequestOptions,
    ): Promise<ResponseEnvelope<R>> => {
      if (env.kind === "worker.announce") events.push("announce");
      return originalSend(env, options);
    };
    void inner;
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const worker = startWorker(network, "announce", (target) => {
      target.register("work", () => "ok", { version: "v1" });
    });
    await worker.start();
    await vi.waitFor(() => {
      expect(events).toContain("announce");
    });
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(warn).not.toHaveBeenCalled();
    warn.mockRestore();
    expect(events).toEqual([
      "subscribe:workers.announce.v1",
      "announce",
    ]);
    const announce = network.sent.find((env) => env.kind === "worker.announce");
    expect(announce?.data).toEqual({
      group: "announce",
      declaration: [{ function: "work", version: "v1" }],
    });
    await worker.stop();
  });

  it("sends no announce for a legacy-only worker", async () => {
    const network = new RecordingNetwork();
    const worker = startWorker(network, "legacy-announce", (target) => {
      target.register("work", () => "ok");
    });
    await worker.start();
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(network.sent.some((env) => env.kind === "worker.announce")).toBe(false);
    await worker.stop();
  });

  it("does not stop the worker when announce fails", async () => {
    const network = new RecordingNetwork();
    network.send = async <D, R>(
      env: RequestEnvelope<D>,
      _options?: NetworkRequestOptions,
    ): Promise<ResponseEnvelope<R>> => {
      if (env.kind === "worker.announce") throw new Error("announce unavailable");
      return network.inner.send<D, R>(env);
    };
    const unhandled: unknown[] = [];
    const onUnhandled = (reason: unknown) => unhandled.push(reason);
    process.on("unhandledRejection", onUnhandled);
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    try {
      const worker = startWorker(network, "announce-failure", (target) => {
        target.register("work", () => "ok", { version: "v1" });
      });
      await expect(worker.start()).resolves.toBeUndefined();
      await vi.waitFor(() => {
        expect(warn).toHaveBeenCalledWith(expect.stringContaining("announce unavailable"));
      });
      await new Promise((resolve) => setTimeout(resolve, 10));
      expect(unhandled).toEqual([]);
      expect(worker.subscriptionSubjectsForTest()).toHaveLength(1);
      await worker.stop();
    } finally {
      process.off("unhandledRejection", onUnhandled);
      warn.mockRestore();
    }
  });
});

describe("version mismatch is not mine", () => {
  it("only treats a 409 refusal as version_mismatch", () => {
    expect(isVersionMismatch(Object.assign(new Error("version_mismatch"), {
      status: 409,
      response: { data: "ownership lost during version_mismatch check" },
    }))).toBe(false);
    expect(isVersionMismatch(Object.assign(new Error("version_mismatch"), {
      status: 500,
    }))).toBe(false);
    expect(isVersionMismatch(Object.assign(new Error("conflict"), {
      status: 409,
      response: { data: { reason: "other" } },
    }))).toBe(false);
    expect(isVersionMismatch(Object.assign(new Error("conflict"), {
      status: 409,
      response: { data: undefined },
    }))).toBe(false);
  });

  class VersionMismatchNetwork extends RecordingNetwork {
    acquires = 0;
    fulfills = 0;
    releases = 0;

    override async send<D, R>(
      env: RequestEnvelope<D>,
      options?: NetworkRequestOptions,
    ): Promise<ResponseEnvelope<R>> {
      if (env.kind === "task.acquire") {
        this.acquires++;
        throw Object.assign(new Error("server error: status 409"), {
          response: {
            kind: "task.acquire",
            head: { corrId: "c", status: 409, version: VERSION },
            data: { reason: "version_mismatch" },
          },
        });
      }
      if (env.kind === "task.fulfill") this.fulfills++;
      if (env.kind === "task.release") this.releases++;
      return super.send(env, options);
    }
  }

  it("leaves the task untouched, runs no user code, and logs once per task version", async () => {
    const network = new VersionMismatchNetwork();
    let runs = 0;
    const worker = startWorker(network, "mismatch", (target) => {
      target.register("work", () => {
        runs++;
        return "ok";
      }, { version: "v1" });
    });
    await worker.start();

    network.publish("workers.mismatch.v1", executeMessage("t", 0));
    await vi.waitFor(() => expect(network.acquires).toBe(1));
    network.publish("workers.mismatch.v1", executeMessage("t", 0));
    await new Promise((resolve) => setTimeout(resolve, 20));

    expect(runs).toBe(0);
    expect(network.acquires).toBe(2);
    expect(network.fulfills).toBe(0);
    expect(network.releases).toBe(0);
    expect(worker.retryAttempt("t")).toBe(0);
    expect(console.debug).toHaveBeenCalledTimes(1);
    expect(vi.mocked(console.debug).mock.calls[0]?.[0]).toContain("not served");
    await worker.stop();
  });

  it("bounds the once-per-task-version log suppression", () => {
    const worker = Worker.createLocal(new LocalNetwork(), "mismatch-bound", "pid");
    const state = worker as unknown as {
      noteVersionMismatch(taskId: string, version: number): void;
      versionMismatchLogs: Set<string>;
    };
    for (let index = 0; index < 1_100; index++) {
      state.noteVersionMismatch(`task-${index}`, 0);
    }
    expect(state.versionMismatchLogs.size).toBe(1_024);
  });

  it("recognizes the Connect error message form of version_mismatch", async () => {
    class ConnectMismatchNetwork extends RecordingNetwork {
      override async send<D, R>(
        env: RequestEnvelope<D>,
        options?: NetworkRequestOptions,
      ): Promise<ResponseEnvelope<R>> {
        if (env.kind === "task.acquire") {
          this.sent.push(env as RequestEnvelope);
          throw Object.assign(new Error("server error: status 409"), {
            response: {
              kind: "task.acquire",
              head: { corrId: "c", status: 409, version: VERSION },
              data: "task.acquire failed: version_mismatch: worker does not serve the recorded function version",
            },
          });
        }
        return super.send(env, options);
      }
    }
    const network = new ConnectMismatchNetwork();
    let runs = 0;
    const worker = startWorker(network, "connect-mismatch", (target) => {
      target.register("work", () => {
        runs++;
        return "ok";
      }, { version: "v1" });
    });
    await worker.start();
    network.publish("workers.connect-mismatch.v1", executeMessage("t", 0));
    await vi.waitFor(() => expect(network.sent.some((env) => env.kind === "task.acquire")).toBe(true));
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(runs).toBe(0);
    expect(console.debug).toHaveBeenCalledTimes(1);
    await worker.stop();
  });
});

describe("local versioned delivery", () => {
  it("requires the declared function and version before creating the first lease", async () => {
    const network = new LocalNetwork();
    const id = "first-claim";
    const acquire = (declaration?: { function: string; version: string }[]) => network.send({
      kind: "task.acquire", head: HEAD,
      data: { id, pid: "worker", version: 0, ttl: 30_000, ...(declaration && { declaration }) },
    });
    try {
      await network.send({
        kind: "promise.create", head: HEAD,
        data: {
          id, timeoutAt: Date.now() + 60_000,
          tags: { "workflow:target": "workers.orders", "workflow:fn": "work", "workflow:fn-version": "v2" },
        },
      });
      await expect(acquire()).rejects.toSatisfy(isVersionMismatch);
      await expect(acquire([])).rejects.toSatisfy(isVersionMismatch);
      await expect(acquire([{ function: "other", version: "v2" }])).rejects.toSatisfy(isVersionMismatch);
      await expect(acquire([{ function: "work", version: "v1" }])).rejects.toSatisfy(isVersionMismatch);
      await expect(network.send({ kind: "task.get", head: HEAD, data: { id } })).rejects.toMatchObject({ status: 404 });
      await expect(acquire([{ function: "work", version: "v2" }])).resolves.toMatchObject({
        data: { task: { state: "acquired", version: 1, attempt: 1 } },
      });
    } finally {
      await network.close();
    }
  });

  it.each([undefined, "v2"])("runs inline compensation for registration %s", async (version) => {
    const client = Client.local();
    const send = vi.spyOn(LocalNetwork.prototype, "send");
    const undo = vi.fn();
    const id = "compensate";
    try {
      client.register("work", function* (ctx: Context) {
        yield* ctx.step(() => "reserved");
        return yield* ctx.compensate([
          { actionKey: "release", targetChildId: `${id}.0`, run: undo },
        ], { failure: new Error("charge failed") });
      }, version === undefined ? {} : { version });
      await client.workflows.start(id, "work", [], { version });
      await vi.waitFor(async () => expect((await client.getCompensation(id)).record.outcome).toBe("completed"));
      expect(undo).toHaveBeenCalledOnce();
      const claim = send.mock.calls.find(([env]) => env.kind === "task.acquire")?.[0];
      expect(claim).toBeDefined();
      const data = claim?.data as { declaration?: unknown };
      expect(data.declaration).toEqual(version === undefined ? undefined : [{ function: "work", version }]);
    } finally {
      await client.close();
    }
  });

  it("leaves a pending versioned run for the matching inline handler", async () => {
    const client = Client.local();
    const wrong = vi.fn(() => "wrong");
    try {
      client.register("work", wrong, { version: "v1" });
      client.register("work", () => "correct", { version: "v2" });
      await client.promises.create("existing", {
        timeoutAt: Date.now() + 60_000,
        tags: { "workflow:target": "workers.local", "workflow:fn": "work", "workflow:fn-version": "v2" },
      });
      const handle = await client.workflows.start("existing", "work", [], { version: "v1" });
      await client.workflows.start("existing", "work", [], { version: "v2" });
      await expect(handle.result()).resolves.toBe("correct");
      expect(wrong).not.toHaveBeenCalled();
    } finally {
      await client.close();
    }
  });

  it("rotates released tasks between matching replicas on plain and NATS worker targets", async () => {
    const network = new RecordingNetwork();
    const group = "orders/eu";
    const target = workerSubject(group);
    const runs: string[] = [];
    const legacy = Worker.createLocal(network, group, "legacy");
    legacy.register("work", () => runs.push("legacy"));
    const collision = Worker.createLocal(network, `${group}.v2`, "collision");
    collision.register("work", () => runs.push("collision"));
    const other = Worker.createLocal(network, group, "other");
    other.register("other", () => runs.push("other"), { version: "v2" });
    const replicas = ["one", "two"].map((pid) => {
      const worker = Worker.createLocal(network, group, pid);
      worker.register("work", () => runs.push(pid), { version: "v2" });
      return worker;
    });
    const workers = [legacy, collision, other, ...replicas];
    try {
      for (const worker of workers) await worker.start();
      await createReleasedTask(network, "first", "work", target, "v2");
      await createReleasedTask(network, "second", "work", `nats://${target}`, "v2");
      await vi.waitFor(() => expect(runs).toEqual(["one", "two"]));
      const acquires = network.sent.filter((env) => env.kind === "task.acquire");
      expect(acquires.map((env) => (env.data as { pid: string }).pid).sort())
        .toEqual(["collision", "collision", "one", "other", "other", "two"]);
    } finally {
      await Promise.all(workers.map((worker) => worker.stop()));
    }
  });

  it("refuses mismatched declarations without advancing the lease", async () => {
    const network = new LocalNetwork();
    const acquire = (fn?: string, version?: string) => network.send({
      kind: "task.acquire",
      head: HEAD,
      data: {
        id: "versioned", version: 1, pid: "replica", ttl: 30_000,
        ...(fn ? { declaration: [{ function: fn, version }] } : {}),
      },
    });
    try {
      await createReleasedTask(network, "versioned", "work", "workers.orders", "v2");
      await expect(acquire()).rejects.toSatisfy(isVersionMismatch);
      await expect(acquire("other", "v2")).rejects.toSatisfy(isVersionMismatch);
      await expect(acquire("work", "v1")).rejects.toSatisfy(isVersionMismatch);
      await expect(acquire("work", "v2")).resolves.toMatchObject({
        data: { task: { state: "acquired", version: 2 } },
      });
    } finally {
      await network.close();
    }
  });

  it("requires matching task.create action tags before re-acquiring a versioned task", async () => {
    const network = new LocalNetwork();
    const id = "reacquire";
    const target = "workers.orders";
    const read = async () => (await network.send({ kind: "task.get", head: HEAD, data: { id } })).data;
    try {
      await createReleasedTask(network, id, "work", target, "v2");
      const pending = await read();
      for (const tags of [
        { "workflow:fn": "work" },
        { "workflow:fn-version": "v2" },
        { "workflow:fn": "work", "workflow:fn-version": "v1" },
        { "workflow:fn": "other", "workflow:fn-version": "v2" },
      ]) {
        await expect(createTask(network, id, { "workflow:target": target, ...tags })).rejects.toMatchObject({
          status: 409,
          response: { data: { code: "version_mismatch", reason: "version_mismatch", function: "work", version: "v2" } },
        });
        expect(await read()).toEqual(pending);
      }
      await expect(createTask(network, id, {
        "workflow:target": target, "workflow:fn": "work", "workflow:fn-version": "v2",
      })).resolves.toMatchObject({ data: { task: { state: "acquired", version: 2, attempt: 2 } } });
    } finally {
      await network.close();
    }
  });

  it("checks task.create against a versioned promise before its first local lease", async () => {
    const network = new LocalNetwork();
    const id = "first-lease";
    const tags = { "workflow:target": "workers.orders", "workflow:fn": "work", "workflow:fn-version": "v2" };
    try {
      await network.send({
        kind: "promise.create", head: HEAD, data: { id, timeoutAt: Date.now() + 60_000, tags },
      });
      await expect(createTask(network, id, { ...tags, "workflow:fn-version": "v1" }))
        .rejects.toSatisfy(isVersionMismatch);
      await expect(createTask(network, id, tags)).resolves.toMatchObject({
        data: { task: { state: "acquired", version: 1, attempt: 1 } },
      });
    } finally {
      await network.close();
    }
  });

  it("allows versioned task.create actions to re-acquire legacy tasks", async () => {
    const network = new LocalNetwork();
    try {
      await createReleasedTask(network, "legacy", "work", "workers.orders");
      await expect(createTask(network, "legacy", {
        "workflow:target": "workers.orders", "workflow:fn": "work", "workflow:fn-version": "v2",
      })).resolves.toMatchObject({ data: { task: { state: "acquired", version: 2 } } });
    } finally {
      await network.close();
    }
  });

  it("preserves non-worker targets and malformed version tokens", async () => {
    const network = new LocalNetwork();
    const receive = vi.fn();
    try {
      await network.subscribe("custom.orders", receive);
      await network.subscribe("workers.orders", receive);
      await createReleasedTask(network, "custom", "work", "custom.orders", "v2");
      await createReleasedTask(network, "invalid", "work", "workers.orders", "bad.token");
      expect(receive).toHaveBeenCalledTimes(2);
    } finally {
      await network.close();
    }
  });
});

describe("duplicate delivery across subscriptions", () => {
  it("executes at most once per task id and lease version", async () => {
    const network = new RecordingNetwork();
    let runs = 0;
    const worker = startWorker(network, "dedup-version", (target) => {
      const handler = async (): Promise<string> => {
        runs++;
        await new Promise((resolve) => setTimeout(resolve, 20));
        return "ok";
      };
      target.register("work", handler);
      target.register("work", handler, { version: "v1" });
    });
    await worker.start();
    await createReleasedTask(network, "dup", "work", "workers.dedup-version");

    network.publish("workers.dedup-version", executeMessage("dup", 1));
    network.publish("workers.dedup-version.v1", executeMessage("dup", 1));
    await vi.waitFor(() => expect(runs).toBe(1));
    await new Promise((resolve) => setTimeout(resolve, 50));

    expect(runs).toBe(1);
    expect(network.sent.filter((env) => env.kind === "task.acquire")).toHaveLength(1);
    await worker.stop();
  });
});

describe("function version start tags", () => {
  it("a plain name is legacy and writes no function version tag", async () => {
    const client = Client.local({ group: "legacy-tag" });
    client.register("work", async () => "ok");
    const handle = await client.workflows.start("legacy-run", "work", []);
    const promise = await client.promises.get("legacy-run");
    expect("workflow:fn-version" in promise.tags).toBe(false);
    await expect(handle.result()).resolves.toBe("ok");
  });

  it("writes the version tag on a local versioned start", async () => {
    const client = Client.local({ group: "versioned-tag" });
    client.register("work", async () => "ok", { version: "v2" });
    const handle = await client.workflows.start("versioned-run", "work", [], {
      version: "v2",
    });
    const promise = await client.promises.get("versioned-run");
    expect(promise.tags["workflow:fn-version"]).toBe("v2");
    await expect(handle.result()).resolves.toBe("ok");
  });

  it("uses a typed definition version at registration and start", async () => {
    const client = Client.local({ group: "typed-tag" });
    const definition = defineWorkflow({
      name: "typedWork",
      version: "v3",
      handler: async (_ctx, input: { value: number }) => input.value,
    });
    client.register(definition);
    const handle = await client.workflows.start("typed-run", definition, { value: 7 });
    const promise = await client.promises.get("typed-run");
    expect(promise.tags["workflow:fn-version"]).toBe("v3");
    await expect(handle.result()).resolves.toBe(7);
  });

  it("rejects an invalid version at the start call site", async () => {
    const client = Client.local({ group: "invalid-start" });
    client.register("work", async () => "ok", { version: "v1" });
    await expect(
      client.workflows.start("bad-run", "work", [], { version: "bad.version" }),
    ).rejects.toThrow(/function version must match/);
  });

  it("a start without a version does not infer one from the local registry", async () => {
    const client = Client.local({ group: "no-inference" });
    client.register("work", async () => "legacy");
    client.register("work", async () => "v2", { version: "v2" });
    const handle = await client.workflows.start("run", "work", []);
    const promise = await client.promises.get("run");
    expect("workflow:fn-version" in promise.tags).toBe(false);
    await expect(handle.result()).resolves.toBe("legacy");
  });

  it("writes the version tag on the NATS request transport", async () => {
    let published: { data?: { tags?: Record<string, string> } } | undefined;
    const response = {
      kind: "promise.create",
      head: { corrId: "c", status: 200, version: VERSION },
      data: {
        promise: {
          id: "nats-run",
          state: "pending",
          param: {},
          value: {},
          tags: {},
          timeoutAt: 1,
          createdAt: 1,
        },
      },
    };
    const subscription = {
      unsubscribe: () => undefined,
      async *[Symbol.asyncIterator]() {
        yield { data: te.encode(JSON.stringify(response)) };
      },
    };
    const nc = {
      info: {},
      subscribe: () => subscription,
      publish: (_subject: string, body: Uint8Array) => {
        published = JSON.parse(new TextDecoder().decode(body));
      },
      flush: async () => undefined,
    };
    const Ctor = NatsNetwork as unknown as new (
      connection: unknown,
      origin: string,
    ) => NatsNetwork;
    const network = new Ctor(nc, "origin");
    const ClientCtor = Client as unknown as new (
      network: Network,
      codec: typeof defaultCodec,
      group: string,
      pid: string,
      trace: unknown,
      origin: string,
    ) => Client;
    const client = new ClientCtor(network, defaultCodec, "g", "pid", {}, "origin");

    await client.workflows.start("nats-run", "work", [], { version: "v2" });
    expect(published?.data?.tags?.["workflow:fn-version"]).toBe("v2");
  });

  it("writes the version tag on the Connect request transport", async () => {
    const bodies: Array<Record<string, unknown>> = [];
    vi.stubGlobal("fetch", vi.fn(async (_url: string, init?: RequestInit) => {
      bodies.push(JSON.parse(String(init?.body)) as Record<string, unknown>);
      return new Response(JSON.stringify({
        status: 200,
        promise: {
          id: "http-run",
          state: "pending",
          param: {},
          value: {},
          tags: {},
          timeoutAt: 1,
          createdAt: 1,
        },
      }), {
        status: 200,
        headers: { "content-type": "application/json" },
      });
    }));
    const client = await Client.connect({
      natsUrl: "nats://127.0.0.1:1",
      httpUrl: "http://engine.test",
      group: "g",
      origin: "origin",
    });

    await client.workflows.start("http-run", "work", [], { version: "v2" });
    expect(bodies[0]?.["tags"]).toMatchObject({ "workflow:fn-version": "v2" });
    await client.close();
  });
});

describe("function version child tags", () => {
  function context(): Context {
    return new Context({
      corrId: "root",
      network: new LocalNetwork(),
      codec: defaultCodec,
      pid: "pid",
      ttl: 1_000,
      group: "g",
      registry: new FunctionRegistry(),
    });
  }

  function yielded(effect: Generator<Effect, unknown, unknown>): Effect {
    const iteration = effect.next();
    if (iteration.done) throw new Error("expected an effect");
    return iteration.value;
  }

  it("omits the version tag on legacy child calls", () => {
    const ctx = context();
    const rpc = yielded(ctx.rpc("child"));
    const step = yielded(ctx.step(async function child() { return 1; }));
    const begin = yielded(ctx.beginStep(async function child() { return 1; }));
    const detached = yielded(ctx.detached("child"));
    for (const effect of [rpc, step, begin, detached]) {
      const tags = (
        effect as { createReq: { tags: Record<string, string> } }
      ).createReq.tags;
      expect("workflow:fn-version" in tags).toBe(false);
    }
  });

  it("writes the version tag on every child start path through a derived context", () => {
    const ctx = context().with({ version: "v2" });
    const rpc = yielded(ctx.rpc("child"));
    const step = yielded(ctx.step(async function child() { return 1; }));
    const begin = yielded(ctx.beginStep(async function child() { return 1; }));
    const detached = yielded(ctx.detached("child"));
    for (const effect of [rpc, step, begin, detached]) {
      const tags = (
        effect as { createReq: { tags: Record<string, string> } }
      ).createReq.tags;
      expect(tags["workflow:fn-version"]).toBe("v2");
    }
  });

  it("uses a typed definition version for child calls", () => {
    const ctx = context();
    const definition = defineWorkflow({
      name: "typedChild",
      version: "v4",
      handler: async (_ctx, input: { value: number }) => input.value,
    });
    const rpc = yielded(ctx.rpc(definition, { value: 1 }));
    const step = yielded(ctx.step(definition, { value: 1 }));
    for (const effect of [rpc, step]) {
      const tags = (
        effect as { createReq: { tags: Record<string, string> } }
      ).createReq.tags;
      expect(tags["workflow:fn-version"]).toBe("v4");
    }
  });

  it("shares sequence numbers between derived context versions", () => {
    const ctx = context();
    const first = yielded(ctx.with({ version: "v2" }).rpc("a"));
    const second = yielded(ctx.with({ version: "v1" }).rpc("b"));
    expect(first).toMatchObject({ id: "root.0" });
    expect(second).toMatchObject({ id: "root.1" });
  });

  it("rejects an invalid version on a child call", () => {
    const ctx = context();
    const definition = defineWorkflow({
      name: "badChild",
      version: "bad.version",
      handler: async (_ctx, input: { value: number }) => input.value,
    });
    expect(() => ctx.rpc(definition, { value: 1 }).next()).toThrow(
      /function version must match/,
    );
    expect(() => ctx.with({ version: "bad.version" })).toThrow(
      /function version must match/,
    );
  });
});
