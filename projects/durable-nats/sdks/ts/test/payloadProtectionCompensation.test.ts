import { describe, expect, it } from "vitest";
import {
  AuthenticationFailed,
  CancellationNamespace,
  Client,
  CompensationActionUnknownError,
  CompensationPlan,
  FunctionRegistry,
  LocalNetwork,
  Never,
  PayloadProtection,
  ProtectedCodec,
  base64UrlEncode,
  compensationActionId,
  redactedReplayPendingSummary,
  replay,
  replayPending,
  type Context,
  type DurablePromise,
  type Network,
  type Value,
} from "../src/index.js";

const ORIGIN = "orders";
const SENTINEL = "PROTECTED-COMPENSATION-SECRET";

function key(value: number): Uint8Array {
  return new Uint8Array(32).fill(value);
}

function config(): PayloadProtection {
  return new PayloadProtection({
    origins: {
      [ORIGIN]: {
        current: "k2",
        keys: {
          k1: { encryptionKey: key(1), fingerprintKey: key(2), readOnly: true },
          k2: { encryptionKey: key(3), fingerprintKey: key(4) },
        },
      },
    },
  });
}

function codec(protection: PayloadProtection = config()): ProtectedCodec {
  return new ProtectedCodec(ORIGIN, protection);
}

function clientNetwork(client: Client): LocalNetwork {
  return (client as unknown as { network: LocalNetwork }).network;
}

function rawJson(value: unknown): Value {
  return {
    data: base64UrlEncode(new TextEncoder().encode(JSON.stringify(value))),
  };
}

async function startProtectedRun(
  client: Client,
  runId: string,
): Promise<void> {
  await client.promises.create(runId, {
    timeoutAt: Date.now() + 60_000,
    param: [],
    tags: {
      "workflow:fn": "workflow",
      "workflow:target": "workers.test",
      "workflow:branch": runId,
    },
  });
}

describe("protected compensation", () => {
  it("runs a protected plan and keeps failure and action values sealed", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: config() });
    const reserve = () => "seat";
    const charge = () => {
      throw new Error(SENTINEL);
    };
    const release = () => undefined;
    const workflow = function* (ctx: Context): Generator<any, unknown, unknown> {
      const reserveChildId = ctx.nextChildId();
      yield* ctx.step(reserve);
      const chargeChildId = ctx.nextChildId();
      try {
        yield* ctx.step(charge);
      } catch (failure) {
        const plan = CompensationPlan.empty().add({
          actionKey: "release",
          targetChildId: reserveChildId,
          run: release,
          evidence: "reservation released",
        });
        return yield* ctx.compensate(plan, {
          failure,
          failureChildId: chargeChildId,
        });
      }
      return "booked";
    };
    client.register("reserve", reserve);
    client.register("charge", charge, { retry: new Never() });
    client.register("release", release);
    client.register("workflow", workflow, { retry: new Never() });

    const handle = await client.workflows.start("run", "workflow", []);
    await handle.result({ timeoutMs: 2_000 }).catch(() => undefined);

    const compensation = await client.getCompensation("run");
    expect(compensation.record.outcome).toBe("completed");
    expect(compensation.record.actions[0]?.outcome).toBe("completed");

    const root = await client.promises.get("run");
    const action = await client.promises.get(
      compensation.record.actions[0]!.compensationChildId,
    );
    expect(root.value.headers?.["durable-nats:key-alias"]).toBe("k2");
    expect(root.value.headers?.["workflow:error"]).toBe("application");
    expect(action.value.headers?.["durable-nats:key-alias"]).toBe("k2");
    expect(JSON.stringify(root)).not.toContain(SENTINEL);
    expect(JSON.stringify(action)).not.toContain(SENTINEL);

    const protectedCodec = codec();
    const decoded = await protectedCodec.decodeAsync(root.value, {
      promiseId: compensation.record.originalFailure.childId ?? "run",
      field: "value",
      outcome: "rejected",
    }) as { name: string; message: string };
    expect(decoded.message).toContain(SENTINEL);
    await expect(protectedCodec.decodeAsync(action.value, {
      promiseId: action.id,
      field: "value",
      outcome: "resolved",
    })).resolves.toBeNull();
    await client.close();
  });

  it("seals an unknown action outcome into the authenticated failure", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: config() });
    const reserve = () => "seat";
    const charge = () => {
      throw new Error("billing failed");
    };
    const refund = () => {
      throw new CompensationActionUnknownError(
        "provider timed out",
        "provider request timed out",
      );
    };
    const workflow = function* (ctx: Context): Generator<any, unknown, unknown> {
      const reserveChildId = ctx.nextChildId();
      yield* ctx.step(reserve);
      const chargeChildId = ctx.nextChildId();
      try {
        yield* ctx.step(charge);
      } catch (failure) {
        const plan = CompensationPlan.empty().add({
          actionKey: "refund",
          targetChildId: reserveChildId,
          run: refund,
        });
        return yield* ctx.compensate(plan, {
          failure,
          failureChildId: chargeChildId,
        });
      }
      return "booked";
    };
    client.register("reserve", reserve);
    client.register("charge", charge, { retry: new Never() });
    client.register("refund", refund);
    client.register("workflow", workflow, { retry: new Never() });

    const handle = await client.workflows.start("run", "workflow", []);
    await handle.result({ timeoutMs: 2_000 }).catch(() => undefined);

    const compensation = await client.getCompensation("run");
    const action = compensation.record.actions[0]!;
    expect(action.outcome).toBe("unknown");
    expect(action.evidence).toBe("provider request timed out");
    expect(compensation.record.intervention?.status).toBe("open");

    const child = await client.promises.get(action.compensationChildId);
    expect(child.value.headers?.["workflow:error"]).toBe("application");
    expect(child.value.headers?.["durable-nats:key-alias"]).toBe("k2");
    expect(child.value.headers?.["workflow:compensation-outcome"]).toBeUndefined();
    expect(child.value.headers?.["workflow:compensation-evidence"]).toBeUndefined();
    const decoded = await codec().decodeAsync(child.value, {
      promiseId: child.id,
      field: "value",
      outcome: "rejected",
    }) as {
      name: string;
      message: string;
      detail: { compensationOutcome: string; evidence?: string };
    };
    expect(decoded.name).toBe("CompensationActionUnknownError");
    expect(decoded.message).toBe("provider timed out");
    expect(decoded.detail).toEqual({
      compensationOutcome: "unknown",
      evidence: "provider request timed out",
    });
    await client.close();
  });

  it("keeps the clear-origin unknown header form", async () => {
    const client = Client.local({ group: ORIGIN });
    const reserve = () => "seat";
    const charge = () => {
      throw new Error("billing failed");
    };
    const refund = () => {
      throw new CompensationActionUnknownError(
        "provider timed out",
        "provider request timed out",
      );
    };
    const workflow = function* (ctx: Context): Generator<any, unknown, unknown> {
      const reserveChildId = ctx.nextChildId();
      yield* ctx.step(reserve);
      const chargeChildId = ctx.nextChildId();
      try {
        yield* ctx.step(charge);
      } catch (failure) {
        const plan = CompensationPlan.empty().add({
          actionKey: "refund",
          targetChildId: reserveChildId,
          run: refund,
        });
        return yield* ctx.compensate(plan, {
          failure,
          failureChildId: chargeChildId,
        });
      }
      return "booked";
    };
    client.register("reserve", reserve);
    client.register("charge", charge, { retry: new Never() });
    client.register("refund", refund);
    client.register("workflow", workflow, { retry: new Never() });

    const handle = await client.workflows.start("run", "workflow", []);
    await handle.result({ timeoutMs: 2_000 }).catch(() => undefined);
    const compensation = await client.getCompensation("run");
    const action = compensation.record.actions[0]!;
    expect(action.outcome).toBe("unknown");
    const child = await client.promises.get(action.compensationChildId);
    expect(child.value.headers?.["workflow:compensation-outcome"]).toBe("unknown");
    expect(child.value.headers?.["workflow:compensation-evidence"]).toBe(
      "provider request timed out",
    );
    await client.close();
  });

  it("seals a caller-supplied raw Value as a failure object", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: config() });
    await startProtectedRun(client, "run");
    const network = clientNetwork(client);
    const acquired = await network.send<unknown, { task: { version: number } }>({
      kind: "task.acquire",
      head: { corrId: "", version: "" },
      data: { id: "run", version: 0, pid: "worker", ttl: 30_000 },
    });
    const actionId = compensationActionId("run", "run.0", "release");
    await client.compensations.begin("run", {
      pid: "worker",
      version: acquired.data.task.version,
      originalFailure: {
        value: rawJson({ name: "Error", message: SENTINEL }),
      },
      actions: [{ actionId, targetChildId: "run.0" }],
    });

    const record = (await client.getCompensation("run")).record;
    const sealed = record.originalFailure.value;
    expect(sealed.headers?.["durable-nats:key-alias"]).toBe("k2");
    expect(sealed.headers?.["workflow:error"]).toBe("application");
    expect(JSON.stringify(sealed)).not.toContain(SENTINEL);
    await expect(codec().decodeAsync(sealed, {
      promiseId: "run",
      field: "value",
      outcome: "rejected",
    })).resolves.toEqual({ name: "Error", message: SENTINEL });
    await client.close();
  });
});

describe("protected cancellation", () => {
  it("allows cancel and reconcile writes in a protected origin", async () => {
    const record = {
      id: "run",
      cancelId: "cancel-1",
      rootId: "run",
      rootCancelId: "run",
      stage: "accepted",
      winner: "canceled",
      reason: {
        version: 1,
        code: "user",
        detail: "",
        requesterAuthenticated: false,
        requestedAt: 0,
      },
      effect: { certainty: "none" },
      children: [],
      detached: [],
      childrenTruncated: false,
      detachedTruncated: false,
      acceptedAt: 0,
      rootState: "rejected_canceled",
      intentDigest: "intent",
    };
    const promise = {
      id: "run",
      state: "rejected_canceled",
      param: {},
      value: {},
      tags: {},
      timeoutAt: 1,
      createdAt: 0,
    };
    const kinds: string[] = [];
    const network: Network = {
      send: async (env) => {
        kinds.push(env.kind);
        return {
          kind: env.kind,
          head: { corrId: "", status: 200, version: "" },
          data: { cancellation: record, promise, created: true },
        } as never;
      },
      subscribe: async () => () => undefined,
      publish: async () => undefined,
      close: async () => undefined,
    };
    const namespace = new CancellationNamespace(network, codec());
    await expect(namespace.cancel("run", { code: "user" })).resolves.toMatchObject({
      created: true,
    });
    await expect(
      namespace.reconcile("run", { outcome: "no_effect", evidence: "provider" }),
    ).resolves.toMatchObject({ record: { id: "run" } });
    expect(kinds).toEqual(["cancel.request", "cancel.reconcile"]);
  });
});

describe("protected replay failures", () => {
  function tamper(value: Value): Value {
    const envelope = JSON.parse(
      Buffer.from(value.data!, "base64url").toString("utf8"),
    ) as { ciphertext: string };
    envelope.ciphertext = `${envelope.ciphertext.startsWith("A") ? "B" : "A"}${envelope.ciphertext.slice(1)}`;
    return {
      ...value,
      data: base64UrlEncode(Buffer.from(JSON.stringify(envelope), "utf8")),
    };
  }

  async function seedRun(
    client: Client,
    rootId: string,
    options: { corruptChild?: boolean; corruptRoot?: boolean } = {},
  ): Promise<void> {
    const protectedCodec = codec();
    await startProtectedRun(client, rootId);
    const childParam = await protectedCodec.encodeAsync([], {
      promiseId: `${rootId}.0`,
      field: "param",
    });
    const childValue = await protectedCodec.encodeAsync("child", {
      promiseId: `${rootId}.0`,
      field: "value",
      outcome: "resolved",
    });
    const network = clientNetwork(client);
    await network.send({
      kind: "promise.create",
      head: { corrId: "", version: "" },
      data: {
        id: `${rootId}.0`,
        timeoutAt: Date.now() + 60_000,
        param: childParam,
        tags: {
          "workflow:fn": "child",
          "workflow:parent": rootId,
          "workflow:branch": `${rootId}.0`,
        },
      },
    });
    await network.send({
      kind: "promise.settle",
      head: { corrId: "", version: "" },
      data: {
        id: `${rootId}.0`,
        state: "resolved",
        value: options.corruptChild ? tamper(childValue) : childValue,
      },
    });
    if (options.corruptRoot !== undefined) {
      const settled = options.corruptRoot
        ? await protectedCodec.encodeAsync({ ok: true }, {
            promiseId: rootId,
            field: "value",
            outcome: "resolved",
          })
        : await protectedCodec.encodeFailure(
            new Error("stored-boom"),
            { promiseId: rootId, field: "value", errorKind: "application" },
          );
      await network.send({
        kind: "promise.settle",
        head: { corrId: "", version: "" },
        data: {
          id: rootId,
          state: options.corruptRoot ? "resolved" : "rejected",
          value: tamper(settled),
        },
      });
    }
  }

  it("reports stable corrupt error types and reasons and continues the batch", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: config() });
    const child = () => "child";
    const workflow = function* (ctx: Context): Generator<any, unknown, unknown> {
      return yield* ctx.step(child);
    };
    const registry = new FunctionRegistry();
    registry.register("child", child);
    registry.register("workflow", workflow);
    await seedRun(client, "corrupt-run", { corruptChild: true });
    await seedRun(client, "healthy-run");

    const summary = await replayPending({
      network: clientNetwork(client),
      registry,
      fnName: "workflow",
      payloadProtection: config(),
      origin: ORIGIN,
    });
    expect(summary.counts.corrupt).toBe(1);
    expect(summary.counts.completed).toBe(1);
    expect(summary.safeToDeploy).toBe(false);
    const rendered = [String(summary), JSON.stringify(summary)];
    for (const output of rendered) {
      expect(output).toContain("AuthenticationFailed");
      expect(output).toContain("authentication_failed");
      expect(output).not.toContain("ciphertext");
      expect(output).not.toContain("child-secret");
    }
    await client.close();
  });

  it("authenticates a stored rejection when replayed code returns", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: config() });
    const child = () => "child";
    const workflow = function* (ctx: Context): Generator<any, unknown, unknown> {
      yield* ctx.step(child);
      return "patched";
    };
    const registry = new FunctionRegistry();
    registry.register("child", child);
    registry.register("workflow", workflow);
    await seedRun(client, "run", { corruptRoot: false });
    const report = await replay({
      network: clientNetwork(client),
      registry,
      rootId: "run",
      payloadProtection: config(),
      origin: ORIGIN,
    });
    expect(report.outcome.type).toBe("corrupt");
    await client.close();
  });

  it("authenticates a stored result when replayed code raises", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: config() });
    const child = () => "child";
    const workflow = function* (ctx: Context): Generator<any, unknown, unknown> {
      yield* ctx.step(child);
      throw new Error("patched-boom");
    };
    const registry = new FunctionRegistry();
    registry.register("child", child);
    registry.register("workflow", workflow);
    await seedRun(client, "run", { corruptRoot: true });
    const report = await replay({
      network: clientNetwork(client),
      registry,
      rootId: "run",
      payloadProtection: config(),
      origin: ORIGIN,
    });
    expect(report.outcome.type).toBe("corrupt");
    await client.close();
  });

  it("redacts corrupt details from string and JSON exports", () => {
    const report = redactedReplayPendingSummary({
      fnName: "workflow",
      runs: [{
        rootId: "run",
        fnName: "workflow",
        calls: [],
        outcome: {
          type: "corrupt",
          error: new AuthenticationFailed({
            reason: "authentication_failed",
            origin: ORIGIN,
          }),
        },
        providerCalls: 0,
      }],
      counts: {
        completed: 0,
        failed: 0,
        diverged: 0,
        "new-effect": 0,
        frontier: 0,
        corrupt: 1,
      },
      safeToDeploy: false,
      truncated: false,
      inventoryUncertain: false,
    });
    for (const output of [String(report), JSON.stringify(report)]) {
      expect(output).toContain("AuthenticationFailed");
      expect(output).toContain("authentication_failed");
      expect(output).not.toContain("ciphertext-secret");
    }
  });
});

describe("protected worker tag reads", () => {
  it("settles a detached child whose failure cannot be encoded", async () => {
    const { Worker } = await import("../src/index.js");
    const { workerSubject } = await import("../src/network.js");
    const { VERSION } = await import("../src/wire.js");
    const { vi } = await import("vitest");
    class Unstringifiable extends Error {
      constructor() {
        super("placeholder");
        Object.defineProperty(this, "message", {
          get() {
            throw new Error(SENTINEL);
          },
        });
      }
    }
    const network = new LocalNetwork();
    const worker = Worker.createLocal(network, ORIGIN, "worker", {
      ttl: 2_000,
      payloadProtection: config(),
    });
    worker.register("badDetached", () => {
      throw new Unstringifiable();
    }, { retry: new Never() });
    worker.register("workflow", function* (ctx: Context) {
      yield* ctx.detached("badDetached");
      return "started";
    }, { retry: new Never() });
    await worker.start();
    const protectedCodec = codec();
    const param = await protectedCodec.encodeAsync([], {
      promiseId: "run",
      field: "param",
    });
    const action = {
      kind: "promise.create",
      head: { corrId: "", version: VERSION },
      data: {
        id: "run",
        timeoutAt: Date.now() + 60_000,
        param,
        tags: {
          "workflow:fn": "workflow",
          "workflow:target": workerSubject(ORIGIN),
        },
      },
    };
    const response = await network.send<unknown, { task: { version: number } }>({
      kind: "task.create",
      head: { corrId: "", version: "" },
      data: { pid: "seeder", ttl: 30_000, action },
    });
    await network.send({
      kind: "task.release",
      head: { corrId: "", version: "" },
      data: { id: "run", version: response.data.task.version },
    });
    network.publish(workerSubject(ORIGIN), new TextEncoder().encode(JSON.stringify({
      kind: "execute",
      head: { serverUrl: "" },
      data: { task: { id: "run", version: response.data.task.version } },
    })));
    await vi.waitFor(async () => {
      const child = await network.send<{ id: string }, { promise: DurablePromise }>({
        kind: "promise.get",
        head: { corrId: "", version: "" },
        data: { id: "run.d0" },
      });
      expect(child.data.promise.state).toBe("pending");
    });
    const childTask = (network as unknown as {
      tasks: Map<string, { version: number }>;
    }).tasks.get("run.d0");
    expect(childTask).toBeDefined();
    await network.send({
      kind: "task.release",
      head: { corrId: "", version: "" },
      data: { id: "run.d0", version: childTask!.version },
    });
    await vi.waitFor(async () => {
      const child = await network.send<{ id: string }, { promise: DurablePromise }>({
        kind: "promise.get",
        head: { corrId: "", version: "" },
        data: { id: "run.d0" },
      });
      expect(child.data.promise.state).toBe("rejected");
    });
    const child = await network.send<{ id: string }, { promise: DurablePromise }>({
      kind: "promise.get",
      head: { corrId: "", version: "" },
      data: { id: "run.d0" },
    });
    expect(child.data.promise.value.headers?.["workflow:error"]).toBe(
      "protection_failed",
    );
    const failure = await protectedCodec.decodeAsync(child.data.promise.value, {
      promiseId: "run.d0",
      field: "value",
      outcome: "rejected",
    }) as { name: string; message: string };
    expect(failure).toEqual({
      name: "ProtectionError",
      message: "detached child failure could not be encoded",
    });
    expect(JSON.stringify(failure)).not.toContain(SENTINEL);
    await worker.stop();
  });

  it("refuses to execute a protected child with a non-allowlisted tag", async () => {
    const { Worker } = await import("../src/index.js");
    const { workerSubject } = await import("../src/network.js");
    const { VERSION } = await import("../src/wire.js");
    const { vi } = await import("vitest");
    const network = new LocalNetwork();
    const worker = Worker.createLocal(network, ORIGIN, "worker", {
      ttl: 2_000,
      payloadProtection: config(),
    });
    let calls = 0;
    worker.register("workflow", () => {
      calls++;
      return "done";
    });
    await worker.start();
    const protectedCodec = codec();
    const param = await protectedCodec.encodeAsync([], {
      promiseId: "run",
      field: "param",
    });
    const action = {
      kind: "promise.create",
      head: { corrId: "", version: VERSION },
      data: {
        id: "run",
        timeoutAt: Date.now() + 60_000,
        param,
        tags: {
          "workflow:fn": "workflow",
          "workflow:target": workerSubject(ORIGIN),
          "workflow:scope": "elsewhere",
        },
      },
    };
    const response = await network.send<unknown, { task: { version: number } }>({
      kind: "task.create",
      head: { corrId: "", version: "" },
      data: { pid: "seeder", ttl: 30_000, action },
    });
    await network.send({
      kind: "task.release",
      head: { corrId: "", version: "" },
      data: { id: "run", version: response.data.task.version },
    });
    const message = new TextEncoder().encode(JSON.stringify({
      kind: "execute",
      head: { serverUrl: "" },
      data: { task: { id: "run", version: response.data.task.version } },
    }));
    network.publish(workerSubject(ORIGIN), message);
    await vi.waitFor(() => {
      expect(worker.parkedTaskReason("run")).toBe("forbidden_clear_metadata");
    });
    expect(calls).toBe(0);
    expect((await network.send<{ id: string }, { promise: DurablePromise }>({
      kind: "promise.get",
      head: { corrId: "", version: "" },
      data: { id: "run" },
    })).data.promise.state).toBe("pending");
    await worker.stop();
  });
});
