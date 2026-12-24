import { describe, expect, it, vi } from "vitest";
import { z } from "zod";
import {
  Constant,
  Client,
  Context,
  FunctionRegistry,
  LocalNetwork,
  Worker,
  InterruptedError,
  ValueDecodeError,
  defaultCodec,
  replay,
  type Codec,
  type DurablePromise,
  type Network,
  type ReplayReport,
  type RequestEnvelope,
  type ResponseEnvelope,
  type Value,
} from "../src/index.ts";

const valueSchema = z.object({
  data: z.string().optional(),
  headers: z.record(z.string(), z.string()).optional(),
});
const fulfillSchema = z.object({
  id: z.string(),
  version: z.number(),
  action: z.object({
    kind: z.literal("promise.settle"),
    data: z.object({ id: z.string(), state: z.enum(["resolved", "rejected"]), value: valueSchema }),
  }),
});

class AdmissionNetwork implements Network {
  readonly fulfillment = Promise.withResolvers<z.infer<typeof fulfillSchema>>();
  readonly requests: string[] = [];
  readonly children: DurablePromise[] = [];
  /** Children the engine can fetch but did not include in the acquire preload. */
  readonly journalChildren: DurablePromise[] = [];
  /** When set, a suspension is answered with "resume now" and this preload. */
  suspendPreload: DurablePromise[] | undefined;
  private receiver: ((raw: Uint8Array) => void) | undefined;

  constructor(readonly param: Value, readonly interrupted = false, readonly fulfillmentConflict = false) {}

  async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    this.requests.push(env.kind);
    let data: unknown;
    if (env.kind === "task.acquire") {
      const request = z.object({ id: z.string(), version: z.number(), pid: z.string(), ttl: z.number() }).parse(env.data);
      data = {
        task: { id: request.id, state: "acquired", version: request.version + 1, resumes: [] },
        promise: {
          id: request.id, state: "pending", param: valueSchema.parse(this.param), value: {},
          tags: { "workflow:fn": "charge" }, createdAt: 1, timeoutAt: Number.MAX_SAFE_INTEGER,
        },
        preload: this.children,
      };
    } else if (env.kind === "task.fulfill") {
      const request = fulfillSchema.parse(env.data);
      this.fulfillment.resolve(request);
      if (this.fulfillmentConflict) {
        throw Object.assign(new Error("lease moved"), { response: { head: { status: 409 } } });
      }
      data = {};
    } else if (env.kind === "promise.get") {
      const { id } = z.object({ id: z.string() }).parse(env.data);
      const child = [...this.children, ...this.journalChildren].find((promise) => promise.id === id);
      if (child) {
        data = { promise: child };
      } else if (this.interrupted && id === "decode-input.inflight.0") {
        data = {
          promise: { id, state: "pending", param: {}, value: {}, tags: {}, createdAt: 1, timeoutAt: Number.MAX_SAFE_INTEGER },
        };
      } else {
        throw Object.assign(new Error("not found"), { response: { head: { status: 404 } } });
      }
    } else if (env.kind === "promise.settle" || env.kind === "task.heartbeat") {
      data = {};
    } else if (env.kind === "task.create" && this.suspendPreload !== undefined) {
      // A remote call reissues its create on every replay; the child already exists.
      throw Object.assign(new Error("already exists"), { response: { head: { status: 409 } } });
    } else if (env.kind === "task.suspend" && this.suspendPreload !== undefined) {
      const preload = this.suspendPreload;
      return { kind: env.kind, head: { corrId: "", status: 300, version: "2026-04-01" }, data: { preload } as R };
    } else {
      throw new Error(`Unexpected request: ${env.kind}`);
    }
    return { kind: env.kind, head: { corrId: "", status: 200, version: "2026-04-01" }, data: data as R };
  }

  async subscribe(_subject: string, receiver: (raw: Uint8Array) => void): Promise<() => void> {
    this.receiver = receiver;
    return () => { this.receiver = undefined; };
  }

  async publish(_subject: string, raw: Uint8Array): Promise<void> {
    if (!this.receiver) throw new Error("Worker has not subscribed");
    this.receiver(raw);
  }

  async close(): Promise<void> {}

  async deliver(): Promise<z.infer<typeof fulfillSchema>> {
    await this.publish("workers.decode", new TextEncoder().encode(JSON.stringify({
      kind: "execute", data: { task: { id: "decode-input", version: 1 } },
    })));
    const result = await this.fulfillment.promise;
    await new Promise<void>((resolve) => setImmediate(resolve));
    return result;
  }
}

async function runWorker(param: Value, codec: Codec = defaultCodec, interrupted = false, idempotent = !interrupted, fulfillmentConflict = false) {
  const network = new AdmissionNetwork(param, interrupted, fulfillmentConflict);
  const calls: unknown[][] = [];
  const worker = Worker.createLocal(network, "decode", "decode-worker", { codec });
  worker.register("charge", async (_ctx, ...args) => {
    calls.push(args);
    return "charged";
  }, { idempotent });
  await worker.start();
  try {
    const fulfillment = await network.deliver();
    return { calls, settlement: fulfillment.action.data, requests: network.requests };
  } finally {
    await worker.stop();
  }
}

async function storePromise(network: LocalNetwork, id: string, param: Value, fn: string, state: "pending" | "resolved" | "rejected" = "pending", value: Value = {}) {
  await network.send({
    kind: "promise.create", head: { corrId: "", version: "" },
    data: { id, timeoutAt: Date.now() + 60_000, param, tags: { "workflow:fn": fn } },
  });
  if (state !== "pending") {
    await network.send({
      kind: "promise.settle", head: { corrId: "", version: "" }, data: { id, state, value },
    });
  }
}

async function replayOutcome(options: Parameters<typeof replay>[0]): Promise<ReplayReport | Error> {
  try {
    return await replay(options);
  } catch (error) {
    expect(error).toBeInstanceOf(Error);
    return error as Error;
  }
}

function expectDecodeFailure(result: ReplayReport | Error, cause?: Error): void {
  const error = result instanceof Error ? result : result.outcome.type === "failed" ? result.outcome.error : undefined;
  expect(error, "Undecodable bytes must surface an error rather than a completed replay").toBeInstanceOf(Error);
  if (cause) {
    let current: unknown = error;
    while (current instanceof Error && current !== cause) current = current.cause;
    expect(current, "The configured decoder's failure must remain observable").toBe(cause);
  }
}

describe("worker input decoding", () => {
  it.each([{}, { data: "" }, defaultCodec.encode([])])("preserves lawful empty arguments for %j", async (param) => {
    const result = await runWorker(param);
    expect(result.calls).toEqual([[]]);
    expect(result.settlement.state).toBe("resolved");
  });

  it("passes valid arguments without alteration", async () => {
    const result = await runWorker(defaultCodec.encode(["order-7", 125]));
    expect(result.calls).toEqual([["order-7", 125]]);
    expect(result.settlement.state).toBe("resolved");
  });

  it("does not run business code after malformed encoded input", async () => {
    const malformed = { data: "%%%" };
    expect(() => defaultCodec.decode(malformed)).toThrow();
    const result = await runWorker(malformed);
    expect(result.calls).toEqual([]);
    expect(result.settlement.state).toBe("rejected");
    expect(result.settlement.value.headers?.["error"]).toBeTruthy();
    expect(result.settlement.value.headers?.["workflow:error"]).toBe("decode_failed");
    expect(result.settlement.value.headers?.["workflow:decode_field"]).toBe("param");
    expect(result.requests).not.toContain("task.release");
    expect(result.requests).not.toContain("promise.create");
    expect(result.requests).not.toContain("promise.settle");
  });

  it("preserves configured decoder failures before running business code", async () => {
    const failure = new Error("payload schema cannot be decoded");
    const codec: Codec = { encode: (value) => defaultCodec.encode(value), decode: () => { throw failure; } };
    const result = await runWorker(defaultCodec.encode(["order-7"]), codec);
    expect(result.calls).toEqual([]);
    expect(result.settlement.state).toBe("rejected");
    expect(result.settlement.value.headers?.["workflow:error"]).toBe("decode_failed");
    expect(result.settlement.value.headers?.["workflow:decode_field"]).toBe("param");
    expect(JSON.stringify(result.settlement.value)).not.toContain(failure.message);
  });

  it("preserves a prior non-idempotent interrupted outcome despite malformed input", async () => {
    const result = await runWorker({ data: "%%%" }, defaultCodec, true);
    expect(result.calls).toEqual([]);
    expect(result.settlement.state).toBe("rejected");
    expect(result.settlement.value.headers?.["workflow:error"]).toBe("interrupted");
  });

  it("rejects new non-idempotent malformed input before opening an effect marker", async () => {
    const result = await runWorker({ data: "%%%" }, defaultCodec, false, false);
    expect(result.calls).toEqual([]);
    expect(result.settlement.state).toBe("rejected");
    expect(result.settlement.value.headers?.["workflow:error"]).toBe("decode_failed");
    expect(result.requests).not.toContain("promise.create");
  });

  it("abandons a lost lease while rejecting malformed input without running or releasing", async () => {
    const result = await runWorker({ data: "%%%" }, defaultCodec, false, true, true);
    expect(result.calls).toEqual([]);
    expect(result.requests).toEqual([
      "task.acquire",
      "task.fulfill",
      "cancel.get",
    ]);
  });
});

describe("worker preload decoding", () => {
  function preloadedChild(overrides: Partial<DurablePromise> = {}): DurablePromise {
    return {
      id: "decode-input.0",
      state: "pending",
      param: defaultCodec.encode([]),
      value: {},
      tags: { "workflow:fn": "loadOrder" },
      createdAt: 1,
      timeoutAt: Number.MAX_SAFE_INTEGER,
      ...overrides,
    };
  }

  async function runPreloaded(
    child: DurablePromise,
    handler: (ctx: Context, ...args: unknown[]) => unknown,
    codec: Codec = defaultCodec,
    options: { suspendPreload?: DurablePromise[]; earlierAttempts?: number } = {},
  ) {
    const network = new AdmissionNetwork(defaultCodec.encode([]));
    network.children.push(child);
    network.suspendPreload = options.suspendPreload;
    const worker = Worker.createLocal(network, "decode", "decode-worker", { codec });
    worker.register("charge", handler);
    await worker.start();
    const attempts = (worker as unknown as { attemptCounts: Map<string, number> }).attemptCounts;
    if (options.earlierAttempts !== undefined) attempts.set("decode-input", options.earlierAttempts);
    try {
      const fulfilled = await network.deliver();
      return {
        settlement: fulfilled.action.data,
        requests: network.requests,
        attemptTracked: attempts.has("decode-input"),
      };
    } finally {
      await worker.stop();
    }
  }

  it("rejects a corrupt preloaded child value before the handler starts", async () => {
    let calls = 0;
    async function loadOrder() { throw new Error("A settled child must not run again"); }
    const result = await runPreloaded(
      preloadedChild({ state: "resolved", value: { data: "%%%" } }),
      function* (ctx: Context) {
        calls++;
        return yield* ctx.step(loadOrder);
      },
    );
    expect(calls).toBe(0);
    expect(result.settlement.state).toBe("rejected");
    expect(result.settlement.value.headers).toMatchObject({
      "workflow:error": "decode_failed",
      "workflow:decode_field": "value",
      "workflow:decode_promise_sha256": expect.stringMatching(/^[0-9a-f]{64}$/),
    });
    expect(result.requests).not.toContain("task.release");
    expect(result.requests).not.toContain("promise.create");
    expect(result.requests).not.toContain("promise.settle");
  });

  it("rejects a corrupt preloaded child param before the handler starts", async () => {
    let calls = 0;
    async function loadOrder() { throw new Error("A settled child must not run again"); }
    const result = await runPreloaded(
      preloadedChild({
        state: "resolved",
        param: { data: "%%%" },
        value: defaultCodec.encode("readable"),
      }),
      function* (ctx: Context) {
        calls++;
        return yield* ctx.step(loadOrder);
      },
    );
    expect(calls).toBe(0);
    expect(result.settlement.state).toBe("rejected");
    expect(result.settlement.value.headers).toMatchObject({
      "workflow:error": "decode_failed",
      "workflow:decode_field": "param",
      "workflow:decode_promise_sha256": expect.stringMatching(/^[0-9a-f]{64}$/),
    });
    expect(result.requests).not.toContain("task.release");
    expect(result.requests).not.toContain("promise.create");
    expect(result.requests).not.toContain("promise.settle");
  });

  it("stops counting attempts for a task rejected by the preload check", async () => {
    const result = await runPreloaded(
      preloadedChild({ state: "resolved", value: { data: "%%%" } }),
      function* () { return "unreachable"; },
      defaultCodec,
      { earlierAttempts: 2 },
    );
    expect(result.settlement.state).toBe("rejected");
    expect(result.attemptTracked).toBe(false);
  });

  it("rejects a corrupt resolved value that looks interrupted before the handler starts", async () => {
    let calls = 0;
    async function loadOrder() { throw new Error("A settled child must not run again"); }
    const result = await runPreloaded(
      preloadedChild({
        state: "resolved",
        value: { data: "%%%", headers: { "workflow:error": "interrupted" } },
      }),
      function* (ctx: Context) {
        calls++;
        return yield* ctx.step(loadOrder);
      },
    );
    expect(calls).toBe(0);
    expect(result.settlement.state).toBe("rejected");
    expect(result.settlement.value.headers).toMatchObject({
      "workflow:error": "decode_failed",
      "workflow:decode_field": "value",
    });
  });

  it("checks the preload returned by a suspension before the handler replays", async () => {
    let calls = 0;
    const result = await runPreloaded(
      preloadedChild(),
      function* (ctx: Context) {
        calls++;
        return yield* ctx.rpc("loadOrder");
      },
      defaultCodec,
      {
        suspendPreload: [preloadedChild({ state: "resolved", value: { data: "%%%" } })],
        earlierAttempts: 2,
      },
    );
    expect(calls).toBe(1);
    expect(result.requests).toContain("task.suspend");
    expect(result.settlement.state).toBe("rejected");
    expect(result.settlement.value.headers).toMatchObject({
      "workflow:error": "decode_failed",
      "workflow:decode_field": "value",
      "workflow:decode_promise_sha256": expect.stringMatching(/^[0-9a-f]{64}$/),
    });
    expect(result.attemptTracked).toBe(false);
    expect(result.requests).not.toContain("task.release");
    expect(result.requests).not.toContain("promise.create");
  });

  it("reuses the value decoded from a suspension preload when the handler replays", async () => {
    const childValue = defaultCodec.encode({ order: "order-9" });
    let childValueDecodes = 0;
    const codec: Codec = {
      encode: (value) => defaultCodec.encode(value),
      decode: (value) => {
        if (value.data === childValue.data) childValueDecodes++;
        return defaultCodec.decode(value);
      },
    };
    let calls = 0;
    const result = await runPreloaded(
      preloadedChild(),
      function* (ctx: Context) {
        calls++;
        return yield* ctx.rpc("loadOrder");
      },
      codec,
      { suspendPreload: [preloadedChild({ state: "resolved", value: childValue })] },
    );
    expect(calls).toBe(2);
    expect(result.settlement.state).toBe("resolved");
    expect(defaultCodec.decode(result.settlement.value)).toEqual({ order: "order-9" });
    expect(childValueDecodes).toBe(1);
  });

  it("decodes a valid preloaded child value once and reuses it", async () => {
    const childValue = defaultCodec.encode({ order: "order-7" });
    let childValueDecodes = 0;
    const codec: Codec = {
      encode: (value) => defaultCodec.encode(value),
      decode: (value) => {
        if (value.data === childValue.data) childValueDecodes++;
        return defaultCodec.decode(value);
      },
    };
    let calls = 0;
    let received: unknown;
    async function loadOrder() { throw new Error("A settled child must not run again"); }
    const result = await runPreloaded(
      preloadedChild({ state: "resolved", value: childValue }),
      function* (ctx: Context) {
        calls++;
        received = yield* ctx.step(loadOrder);
        return received;
      },
      codec,
    );
    expect(calls).toBe(1);
    expect(received).toEqual({ order: "order-7" });
    expect(result.settlement.state).toBe("resolved");
    expect(childValueDecodes).toBe(1);
  });

  it("does not decode the value of a pending preloaded child", async () => {
    let childCalls = 0;
    async function loadOrder() { childCalls++; return "loaded"; }
    const result = await runPreloaded(
      preloadedChild({ state: "pending", value: { data: "%%%" } }),
      function* (ctx: Context) {
        return yield* ctx.step(loadOrder);
      },
    );
    expect(childCalls).toBe(1);
    expect(result.settlement.state).toBe("resolved");
  });

  it.each(["rejected", "rejected_canceled", "rejected_timedout"] as const)(
    "reads a %s preloaded child value before the handler starts",
    async (state) => {
      let calls = 0;
      let caught: unknown;
      async function loadOrder() { throw new Error("A settled child must not run again"); }
      const result = await runPreloaded(
        preloadedChild({
          state,
          value: defaultCodec.encode({ message: "declined" }),
        }),
        function* (ctx: Context) {
          calls++;
          try {
            yield* ctx.step(loadOrder);
          } catch (error) {
            caught = error;
          }
          return "handled";
        },
      );
      expect(calls).toBe(1);
      expect(caught).toEqual({ message: "declined" });
      expect(result.settlement.state).toBe("resolved");
    },
  );

  it.each(["rejected", "rejected_canceled", "rejected_timedout"] as const)(
    "rejects a corrupt %s preloaded child value before the handler starts",
    async (state) => {
      let calls = 0;
      async function loadOrder() { throw new Error("A settled child must not run again"); }
      const result = await runPreloaded(
        preloadedChild({ state, value: { data: "%%%" } }),
        function* (ctx: Context) {
          calls++;
          return yield* ctx.step(loadOrder);
        },
      );
      expect(calls).toBe(0);
      expect(result.settlement.state).toBe("rejected");
      expect(result.settlement.value.headers?.["workflow:error"]).toBe("decode_failed");
      expect(result.settlement.value.headers?.["workflow:decode_field"]).toBe("value");
      expect(result.requests).not.toContain("task.release");
      expect(result.requests).not.toContain("promise.create");
      expect(result.requests).not.toContain("promise.settle");
    },
  );

  it("does not read the value of an interrupted rejected preloaded child", async () => {
    let calls = 0;
    let caught: unknown;
    async function loadOrder() { throw new Error("A settled child must not run again"); }
    const result = await runPreloaded(
      preloadedChild({
        state: "rejected",
        value: { headers: { "workflow:error": "interrupted" }, data: "%%%" },
      }),
      function* (ctx: Context) {
        calls++;
        try {
          yield* ctx.step(loadOrder);
        } catch (error) {
          caught = error;
        }
        return "handled";
      },
    );
    expect(calls).toBe(1);
    expect(caught).toBeInstanceOf(InterruptedError);
    expect(result.settlement.state).toBe("resolved");
  });
});

describe("live worker child decoding", () => {
  it.each([false, true])("rejects corrupt child data before later effects, nested=%s", async (nested) => {
    const network = new AdmissionNetwork(defaultCodec.encode([]));
    const worker = Worker.createLocal(network, "decode", "decode-worker");
    let nestedCalls = 0;
    let laterEffects = 0;
    async function loadOrder() { throw new Error("A settled child must not execute"); }
    async function sendInvoice() { laterEffects++; }
    function* readOrder(ctx: Context) {
      nestedCalls++;
      return yield* ctx.step(loadOrder);
    }
    worker.register("readOrder", readOrder, { retry: new Constant({ maxAttempts: 3, delayMs: 0 }) });
    worker.register("charge", function* (ctx: Context) {
      try {
        if (nested) yield* ctx.step(readOrder);
        else yield* ctx.step(loadOrder);
      } catch {
        laterEffects++;
      }
      yield* ctx.step(sendInvoice);
    });
    const childId = nested ? "decode-input.0.0" : "decode-input.0";
    if (nested) {
      network.children.push({
        id: "decode-input.0", state: "pending", param: defaultCodec.encode([]), value: {},
        tags: { "workflow:fn": "readOrder" }, createdAt: 1, timeoutAt: Number.MAX_SAFE_INTEGER,
      });
    }
    network.journalChildren.push({
      id: childId, state: "resolved", param: defaultCodec.encode([]), value: { data: "%%%" },
      tags: { "workflow:fn": "loadOrder" }, createdAt: 1, timeoutAt: Number.MAX_SAFE_INTEGER,
    });
    await worker.start();
    try {
      const fulfilled = await network.deliver();
      expect(fulfilled.action.data.state).toBe("rejected");
      expect(fulfilled.action.data.value.headers).toMatchObject({
        "workflow:error": "decode_failed", "workflow:decode_field": "value",
        "workflow:decode_promise_sha256": expect.stringMatching(/^[0-9a-f]{64}$/),
      });
      expect(laterEffects).toBe(0);
      expect(nestedCalls).toBe(nested ? 1 : 0);
      expect(network.requests).not.toContain("task.release");
      expect(network.requests).not.toContain("promise.create");
      expect(network.requests).not.toContain("promise.settle");
    } finally {
      await worker.stop();
    }
  });
});

describe("stored child decoding", () => {
  async function replayChild(value: Value, state: "resolved" | "rejected", codec: Codec = defaultCodec) {
    const network = new LocalNetwork();
    const registry = new FunctionRegistry();
    const received: unknown[] = [];
    async function loadOrder() { throw new Error("A settled child must not run again"); }
    registry.register("checkout", function* (ctx: Context) {
      const order = yield* ctx.step(loadOrder);
      received.push(order);
      return order;
    });
    await storePromise(network, "decode-child", defaultCodec.encode([]), "checkout");
    await storePromise(network, "decode-child.0", defaultCodec.encode([]), "loadOrder", state, value);
    const result = await replayOutcome({ network, registry, rootId: "decode-child", codec });
    return { result, received };
  }

  it("does not return malformed settled child bytes as a workflow result", async () => {
    const { result, received } = await replayChild({ data: "%%%" }, "resolved");
    expectDecodeFailure(result);
    expect(received).toEqual([]);
  });

  it("preserves the configured child decoder failure", async () => {
    const failure = new Error("stored order schema is unavailable");
    const codec: Codec = {
      encode: (value) => defaultCodec.encode(value),
      decode: (value) => { if (value.data === "unreadable-order") throw failure; return defaultCodec.decode(value); },
    };
    const { result, received } = await replayChild({ data: "unreadable-order" }, "resolved", codec);
    expectDecodeFailure(result, failure);
    expect(received).toEqual([]);
  });

  it.each([{}, { headers: { error: "declined" } }])("retains no-data child rejection semantics for %j", async (value) => {
    const { result, received } = await replayChild(value, "rejected");
    expect(result).toMatchObject({ outcome: { type: "failed", error: undefined } });
    expect(received).toEqual([]);
  });
});

describe("replay root decoding", () => {
  it("does not enter workflow code when recorded arguments cannot be decoded", async () => {
    const network = new LocalNetwork();
    const registry = new FunctionRegistry();
    let calls = 0;
    registry.register("checkout", function* () { calls++; return "charged"; });
    await storePromise(network, "decode-root-input", { data: "%%%" }, "checkout");
    const result = await replayOutcome({ network, registry, rootId: "decode-root-input" });
    expectDecodeFailure(result);
    expect(calls).toBe(0);
  });

  it("does not report a corrupt stored result as matching undefined", async () => {
    const network = new LocalNetwork();
    const registry = new FunctionRegistry();
    registry.register("checkout", function* () { return undefined; });
    await storePromise(network, "decode-root-result", defaultCodec.encode([]), "checkout", "resolved", { data: "%%%" });
    const result = await replayOutcome({ network, registry, rootId: "decode-root-result" });
    expectDecodeFailure(result);
  });

  it.each([{}, { data: "" }])("accepts a lawful empty stored result %j", async (value) => {
    const network = new LocalNetwork();
    const registry = new FunctionRegistry();
    registry.register("checkout", function* () { return undefined; });
    await storePromise(network, "decode-empty-result", defaultCodec.encode([]), "checkout", "resolved", value);
    const result = await replay({ network, registry, rootId: "decode-empty-result" });
    expect(result.outcome).toEqual({ type: "completed", value: undefined, matchesStored: true });
  });

  it("retains header-only stored business rejection matching", async () => {
    const network = new LocalNetwork();
    const registry = new FunctionRegistry();
    registry.register("checkout", function* () { throw new Error("declined"); });
    await storePromise(network, "decode-header-rejection", defaultCodec.encode([]), "checkout", "rejected", { headers: { error: JSON.stringify({ message: "declined" }) } });
    const result = await replay({ network, registry, rootId: "decode-header-rejection" });
    expect(result.outcome).toMatchObject({ type: "failed", error: expect.objectContaining({ message: "declined" }), matchesStored: true });
  });

  it.each(["pending", "resolved"] as const)("reports the correct field for a corrupt %s version marker", async (state) => {
    const network = new LocalNetwork();
    const registry = new FunctionRegistry();
    registry.register("checkout", function* (ctx: Context) { return yield* ctx.version("schema", 1); });
    await storePromise(network, "decode-version", defaultCodec.encode([]), "checkout");
    await storePromise(network, "decode-version.version.schema", { data: "%%%" }, "marker", state, { data: "%%%" });
    const result = await replayOutcome({ network, registry, rootId: "decode-version" });
    expect(result).toBeInstanceOf(ValueDecodeError);
    expect(result).toMatchObject({ promiseId: "decode-version.version.schema", field: state === "pending" ? "param" : "value" });
  });
});

describe("local client child decoding", () => {
  it("settles corruption explicitly without retrying the workflow or echoing decoder detail", async () => {
    const failure = new Error("private decoder detail");
    const stored = defaultCodec.encode("unreadable-order");
    const client = Client.local({ codec: {
      encode: (value) => defaultCodec.encode(value),
      decode: (value) => { if (value.data === stored.data) throw failure; return defaultCodec.decode(value); },
    } });
    let workflowCalls = 0;
    let laterEffects = 0;
    async function loadOrder() { throw new Error("A settled child must not execute"); }
    client.register("checkout", function* (ctx: Context) {
      workflowCalls++;
      const order = yield* ctx.step(loadOrder);
      laterEffects++;
      return order;
    }, { retry: new Constant({ maxAttempts: 3, delayMs: 0 }) });
    await client.promises.create("local-decode.0", { timeoutAt: Date.now() + 60_000, tags: { "workflow:fn": "loadOrder" } });
    await client.promises.resolve("local-decode.0", "unreadable-order");
    try {
      await client.workflows.start("local-decode", "checkout");
      await vi.waitFor(async () => {
        const root = await client.promises.get("local-decode");
        expect(root.state).toBe("rejected");
        expect(root.value.headers?.["workflow:error"]).toBe("decode_failed");
        expect(JSON.stringify(root.value)).not.toContain(failure.message);
      });
      expect(workflowCalls).toBe(1);
      expect(laterEffects).toBe(0);
    } finally {
      await client.close();
    }
  });
});
