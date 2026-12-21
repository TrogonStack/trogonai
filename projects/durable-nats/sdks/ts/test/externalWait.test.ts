import { describe, expect, it, vi } from "vitest";
import {
  Client,
  Context,
  FunctionRegistry,
  LocalNetwork,
  PromiseNamespace,
  WaitNamespace,
  Worker,
  defaultCodec,
  replay,
  runCoroutine,
  type DurablePromise,
  type Effect,
  type RequestEnvelope,
  type ResponseEnvelope,
  type SleepEffect,
} from "../src/index.js";

const WAIT_ID = "order-42/approval";

function waitNamespace(network: LocalNetwork) {
  return new WaitNamespace(new PromiseNamespace(network, defaultCodec));
}

async function createRoot(network: LocalNetwork, id: string): Promise<void> {
  await network.send({
    kind: "promise.create",
    head: { corrId: "", version: "" },
    data: {
      id,
      timeoutAt: Date.now() + 60_000,
      param: defaultCodec.encode([]),
      tags: { "workflow:fn": "approvalWorkflow" },
    },
  });
}

async function attempt(
  network: LocalNetwork,
  rootId: string,
  fn: (ctx: Context) => Generator<Effect, unknown, unknown>,
) {
  const registry = new FunctionRegistry();
  const ctx = new Context({
    corrId: rootId,
    attempt: 0,
    network,
    codec: defaultCodec,
    pid: "test-worker",
    ttl: 30_000,
    group: "test",
    registry,
  });
  return runCoroutine(rootId, fn(ctx), {
    network,
    codec: defaultCodec,
    pid: "test-worker",
    ttl: 30_000,
    group: "test",
    registry,
  });
}

class SpyNetwork extends LocalNetwork {
  readonly kinds: string[] = [];

  override async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    this.kinds.push(env.kind);
    return super.send<D, R>(env);
  }
}

function executeMessage(id: string, version: number): Uint8Array {
  return new TextEncoder().encode(JSON.stringify({
    kind: "execute",
    head: { serverUrl: "" },
    data: { task: { id, version } },
  }));
}

async function createReleasedTask(
  network: LocalNetwork,
  id: string,
  functionName: string,
  group: string,
): Promise<void> {
  const create = {
    kind: "promise.create",
    head: { corrId: "", version: "" },
    data: {
      id,
      timeoutAt: Date.now() + 60_000,
      param: defaultCodec.encode([]),
      tags: { "workflow:fn": functionName, "workflow:target": `workers.${group}` },
    },
  };
  const response = await network.send<unknown, { task: { version: number } }>({
    kind: "task.create",
    head: { corrId: "", version: "" },
    data: { pid: "starter", ttl: 30_000, action: create },
  });
  await network.send({
    kind: "task.release",
    head: { corrId: "", version: "" },
    data: { id, version: response.data.task.version },
  });
}

describe("one-time external waits", () => {
  it("waits by ID without claiming a sequence and resumes from the recorded value", async () => {
    const network = new LocalNetwork();
    await createRoot(network, "wait-late");

    const pending = await attempt(network, "wait-late", function* (ctx: Context) {
      const decision = yield* ctx.external<{ approved: boolean }>(WAIT_ID);
      return decision.approved ? "approved" : "rejected";
    });

    expect(pending).toEqual({ type: "suspended", awaiting: [WAIT_ID] });
    expect(await network.send({
      kind: "promise.get",
      head: { corrId: "", version: "" },
      data: { id: "wait-late.0" },
    }).catch(() => undefined)).toBeUndefined();

    const waits = waitNamespace(network);
    const settled = await waits.resolve(WAIT_ID, { approved: true });
    expect(settled.state).toBe("resolved");

    const resumed = await attempt(network, "wait-late", function* (ctx: Context) {
      const decision = yield* ctx.external<{ approved: boolean }>(WAIT_ID);
      return decision.approved ? "approved" : "rejected";
    });
    expect(resumed).toEqual({ type: "done", value: "approved" });
  });

  it("lets approval arrive before the waiter starts", async () => {
    const client = Client.local({ group: "early" });
    client.register("approvalWorkflow", function* (ctx: Context) {
      const decision = yield* ctx.external<{ approved: boolean }>(WAIT_ID);
      return decision.approved ? "approved" : "rejected";
    });

    await client.waits.resolve(WAIT_ID, { approved: true });
    const handle = await client.workflows.start("early-order", "approvalWorkflow");

    await expect(handle.result()).resolves.toBe("approved");
    const wait = await client.promises.get(WAIT_ID);
    expect(wait.tags["workflow:external"]).toBe("true");
    await client.close();
  });

  it("resumes on a replacement worker after settlement while no worker is running", async () => {
    const network = new SpyNetwork();
    const waits = waitNamespace(network);
    const promises = new PromiseNamespace(network, defaultCodec);
    const group = "replacement";
    const rootId = "replacement-order";
    const register = (worker: Worker) => {
      worker.register("approvalWorkflow", function* (ctx: Context) {
        const decision = yield* ctx.external<{ approved: boolean }>(WAIT_ID);
        return decision.approved ? "approved" : "rejected";
      });
    };

    const firstWorker = Worker.createLocal(network, group, "worker-1", { ttl: 2_000 });
    register(firstWorker);
    await firstWorker.start();
    await createReleasedTask(network, rootId, "approvalWorkflow", group);
    network.publish(`workers.${group}`, executeMessage(rootId, 1));

    await vi.waitFor(() => expect(network.kinds).toContain("task.suspend"));
    await firstWorker.stop();
    expect((await promises.get(WAIT_ID)).state).toBe("pending");

    await waits.resolve(WAIT_ID, { approved: true });
    expect((await promises.get(WAIT_ID)).state).toBe("resolved");

    const replacementWorker = Worker.createLocal(network, group, "worker-2", { ttl: 2_000 });
    register(replacementWorker);
    await replacementWorker.start();
    network.publish(`workers.${group}`, executeMessage(rootId, 2));

    await vi.waitFor(async () => {
      expect((await promises.get(rootId)).state).toBe("resolved");
    });
    const root = await promises.get(rootId);
    expect(defaultCodec.decode(root.value)).toBe("approved");
    await replacementWorker.stop();
  });

  it("keeps the first outcome for identical and conflicting repeated settlements", async () => {
    const client = Client.local({ group: "repeat" });

    const first = await client.waits.resolve(WAIT_ID, { approved: true });
    const identical = await client.waits.resolve(WAIT_ID, { approved: true });
    const conflicting = await client.waits.settle(WAIT_ID, { approved: false });
    const rejected = await client.waits.reject(WAIT_ID, { reason: "too late" });

    for (const settled of [first, identical, conflicting, rejected]) {
      expect(settled.state).toBe("resolved");
      expect(defaultCodec.decode(settled.value)).toEqual({ approved: true });
    }
    await client.close();
  });

  it("delivers a rejected wait to the workflow", async () => {
    const client = Client.local({ group: "rejected" });
    client.register("approvalWorkflow", function* (ctx: Context) {
      try {
        yield* ctx.external(WAIT_ID);
        return "approved";
      } catch {
        return "rejected";
      }
    });

    await client.waits.reject(WAIT_ID, { reason: "not approved" });
    const handle = await client.workflows.start("rejected-order", "approvalWorkflow");

    await expect(handle.result()).resolves.toBe("rejected");
    await client.close();
  });

  it("does not accept an unrelated resolved promise as an approval", async () => {
    const client = Client.local({ group: "collision" });
    try {
      await client.promises.create(WAIT_ID, { timeoutAt: Date.now() + 60_000 });
      await client.promises.resolve(WAIT_ID, "unrelated");
      client.register("order", function* (ctx: Context) {
        try {
          return yield* ctx.external<string>(WAIT_ID);
        } catch (error) {
          return (error as Error).message;
        }
      });
      const order = await client.workflows.start("order-with-collision", "order");
      expect(await order.result()).toMatch(/not an external wait/);
    } finally {
      await client.close();
    }
  });

  it.each([1.5, Number.MAX_SAFE_INTEGER + 1])("rejects an unrepresentable timeout %s before creating a wait", async (timeoutAt) => {
    const client = Client.local();
    try {
      await expect(client.waits.resolve(WAIT_ID, true, { timeoutAt })).rejects.toThrow(RangeError);
      await expect(client.promises.get(WAIT_ID)).rejects.toThrow();
    } finally {
      await client.close();
    }
  });

  it("refuses to settle an existing non-external promise", async () => {
    const client = Client.local({ group: "safety" });
    await client.promises.create("plain-promise", { timeoutAt: Date.now() + 60_000 });

    await expect(client.waits.resolve("plain-promise", "value")).rejects.toThrow(/not an external wait/);
    expect((await client.promises.get("plain-promise")).state).toBe("pending");
    await client.close();
  });

  it("resumes a wait recorded by the legacy hand-built effect", async () => {
    const network = new LocalNetwork();
    const rootId = "legacy-order";
    const legacyId = "legacy-order/approval";
    await createRoot(network, rootId);

    const legacy = await attempt(network, rootId, function* (): Generator<Effect, unknown, unknown> {
      const effect: SleepEffect = {
        kind: "sleep",
        id: legacyId,
        until: 2_000_000_000_000,
        createReq: {
          id: legacyId,
          timeoutAt: 2_000_000_000_000,
          param: { headers: {}, data: "" },
          tags: { "workflow:external": "true" },
        },
      };
      return (yield effect) as { approved: boolean };
    });
    expect(legacy.type).toBe("suspended");

    await waitNamespace(network).resolve(legacyId, { approved: true });
    function* upgradedWorkflow(ctx: Context) {
      const decision = yield* ctx.external<{ approved: boolean }>(legacyId);
      return decision.approved ? "approved" : "rejected";
    }
    const upgraded = await attempt(network, rootId, upgradedWorkflow);
    expect(upgraded).toEqual({ type: "done", value: "approved" });

    const registry = new FunctionRegistry();
    registry.register("approvalWorkflow", upgradedWorkflow as (...args: unknown[]) => unknown);
    const report = await replay({ network, registry, rootId });

    expect(report.calls).toMatchObject([
      {
        seq: null,
        childId: legacyId,
        kind: "external",
        stored: { state: "resolved", value: { approved: true } },
      },
    ]);
    expect(report.outcome).toMatchObject({ type: "completed", value: "approved" });
  });

  it("labels one-time approvals external and real timers sleep in replay reports", async () => {
    const network = new LocalNetwork();
    const rootId = "replay-labels";
    await createRoot(network, rootId);
    const fn = function* (ctx: Context) {
      const decision = yield* ctx.external<{ approved: boolean }>(WAIT_ID);
      yield* ctx.sleep(60_000);
      return decision.approved ? "approved" : "rejected";
    };

    const waiting = await attempt(network, rootId, fn);
    expect(waiting).toEqual({ type: "suspended", awaiting: [WAIT_ID] });

    const registry = new FunctionRegistry();
    registry.register("approvalWorkflow", fn as (...args: unknown[]) => unknown);
    const pending = await replay({ network, registry, rootId });
    expect(pending.calls).toMatchObject([
      { kind: "external", childId: WAIT_ID, seq: null, stored: { state: "pending" } },
    ]);
    expect(pending.outcome).toEqual({ type: "frontier", childId: WAIT_ID });

    await waitNamespace(network).resolve(WAIT_ID, { approved: true });
    const sleeping = await attempt(network, rootId, fn);
    expect(sleeping).toEqual({ type: "suspended", awaiting: [`${rootId}.0`] });

    const report = await replay({ network, registry, rootId });

    expect(report.calls).toMatchObject([
      {
        seq: null,
        childId: WAIT_ID,
        kind: "external",
        stored: { state: "resolved", value: { approved: true } },
      },
      {
        seq: 0,
        childId: `${rootId}.0`,
        kind: "sleep",
        stored: { state: "pending" },
      },
    ]);
    expect(report.outcome).toEqual({ type: "frontier", childId: `${rootId}.0` });
  });
});
