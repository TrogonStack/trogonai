import { describe, it, expect, vi, afterEach } from "vitest";
import { Context } from "../src/context.js";
import { FunctionRegistry } from "../src/registry.js";
import {
  defaultCodec,
  NondeterminismError,
  replay,
  UUID_NAME,
  type DurablePromise,
  type PromiseSettleData,
  type RequestEnvelope,
  type ResponseEnvelope,
} from "../src/index.js";
import { SpyNetwork, attempt, getPromise, runToSettlement } from "./helpers/replayHarness.js";

function registryWith(fn: unknown): FunctionRegistry {
  const registry = new FunctionRegistry();
  registry.register("wf", fn as (...args: unknown[]) => unknown);
  return registry;
}

async function charge(_ctx: Context, amount: unknown): Promise<unknown> {
  return { charged: amount };
}

const stamped = function* (ctx: Context) {
  const at = yield* ctx.now();
  const r = yield* ctx.random();
  return { at, r };
};

const UUID_V4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

const identified = function* (ctx: Context) {
  const id = yield* ctx.uuid();
  const other = yield* ctx.uuid();
  return { id, other };
};

class FirstSettlementWinsNetwork extends SpyNetwork {
  private raced = false;

  constructor(
    private readonly childId: string,
    private readonly winner: unknown,
  ) {
    super();
  }

  get didRace(): boolean {
    return this.raced;
  }

  override async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    if (!this.raced && env.kind === "promise.settle") {
      const settle = env.data as PromiseSettleData;
      if (settle.id === this.childId) {
        this.raced = true;
        const winning: RequestEnvelope<PromiseSettleData> = {
          kind: "promise.settle",
          head: env.head,
          data: {
            id: settle.id,
            state: "resolved",
            value: defaultCodec.encode(this.winner),
          },
        };
        await super.send<PromiseSettleData, { promise: DurablePromise }>(winning);
      }
    }
    return super.send<D, R>(env);
  }
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe("ctx.now, ctx.random and ctx.uuid", () => {
  it("record child promises under the reserved names", async () => {
    const network = new SpyNetwork();
    vi.spyOn(Date, "now").mockReturnValue(1_700_000_000_123);
    vi.spyOn(Math, "random").mockReturnValue(0.25);

    const result = await runToSettlement(network, registryWith(stamped), "rec-1", "wf");

    expect(result).toEqual({ type: "done", value: { at: 1_700_000_000_123, r: 0.25 } });
    const now = await getPromise(network, "rec-1.0");
    const random = await getPromise(network, "rec-1.1");
    expect(now?.state).toBe("resolved");
    expect(now?.tags["workflow:fn"]).toBe("durable-nats:now");
    expect(random?.state).toBe("resolved");
    expect(random?.tags["workflow:fn"]).toBe("durable-nats:random");
    expect(network.kinds).not.toContain("task.create");
  });

  it("return the stored values on replay", async () => {
    const network = new SpyNetwork();
    vi.spyOn(Date, "now").mockReturnValue(1_700_000_000_123);
    vi.spyOn(Math, "random").mockReturnValue(0.25);
    await runToSettlement(network, registryWith(stamped), "rec-2", "wf");
    vi.spyOn(Date, "now").mockReturnValue(5);
    vi.spyOn(Math, "random").mockReturnValue(0.9);

    const again = await attempt(network, registryWith(stamped), "rec-2", "wf");

    expect(again).toEqual({ type: "done", value: { at: 1_700_000_000_123, r: 0.25 } });
  });

  it("settle a marker left pending by a crash", async () => {
    const network = new SpyNetwork();
    vi.spyOn(Date, "now").mockReturnValue(77);
    const crash = vi.spyOn(network, "send");
    crash.mockImplementation(async function (this: SpyNetwork, env) {
      if (env.kind === "promise.settle") throw new Error("crash");
      return SpyNetwork.prototype.send.call(this, env);
    });
    await attempt(network, registryWith(stamped), "rec-3", "wf").catch(() => undefined);
    crash.mockRestore();
    expect((await getPromise(network, "rec-3.0"))?.state).toBe("pending");

    const again = await attempt(network, registryWith(stamped), "rec-3", "wf");

    expect(again.type).toBe("done");
    expect((await getPromise(network, "rec-3.0"))?.state).toBe("resolved");
  });

  it("diverge when a now is swapped with a step at the same position", async () => {
    const network = new SpyNetwork();
    await runToSettlement(network, registryWith(stamped), "rec-4", "wf");

    const swapped = registryWith(function* (ctx: Context) {
      yield* ctx.step(charge, 1);
      return "x";
    });
    const error = (await attempt(network, swapped, "rec-4", "wf").catch((e: unknown) => e)) as NondeterminismError;

    expect(error).toBeInstanceOf(NondeterminismError);
    expect(error.expected).toEqual({ kind: "function", name: "durable-nats:now" });
    expect(error.found).toEqual({ kind: "function", name: "charge" });
  });

  it("diverge when a step is swapped with a now", async () => {
    const network = new SpyNetwork();
    const v1 = registryWith(function* (ctx: Context) {
      yield* ctx.step(charge, 1);
      return "x";
    });
    await runToSettlement(network, v1, "rec-5", "wf");

    const error = (await attempt(network, registryWith(stamped), "rec-5", "wf").catch((e: unknown) => e)) as NondeterminismError;

    expect(error).toBeInstanceOf(NondeterminismError);
    expect(error.found).toEqual({ kind: "function", name: "durable-nats:now" });
  });

  it("show in the replay debugger as stored calls", async () => {
    const network = new SpyNetwork();
    vi.spyOn(Date, "now").mockReturnValue(1_700_000_000_123);
    vi.spyOn(Math, "random").mockReturnValue(0.25);
    await runToSettlement(network, registryWith(stamped), "rec-6", "wf");
    const writes = network.kinds.length;

    const report = await replay({ network, registry: registryWith(stamped), rootId: "rec-6" });

    expect(report.outcome).toMatchObject({ type: "completed", matchesStored: true });
    expect(report.calls).toEqual([
      { seq: 0, childId: "rec-6.0", kind: "now", fnName: "durable-nats:now", stored: { state: "resolved", value: 1_700_000_000_123 } },
      { seq: 1, childId: "rec-6.1", kind: "random", fnName: "durable-nats:random", stored: { state: "resolved", value: 0.25 } },
    ]);
    expect(new Set(network.kinds.slice(writes))).toEqual(new Set(["promise.get"]));
  });

  it("report a new effect when patched code adds a now", async () => {
    const network = new SpyNetwork();
    const v1 = registryWith(function* (ctx: Context) {
      yield* ctx.step(charge, 1);
      return "x";
    });
    await runToSettlement(network, v1, "rec-7", "wf");
    const patched = registryWith(function* (ctx: Context) {
      yield* ctx.step(charge, 1);
      yield* ctx.now();
      return "x";
    });

    const report = await replay({ network, registry: patched, rootId: "rec-7" });

    expect(report.outcome).toEqual({ type: "new-effect", childId: "rec-7.1" });
    expect(report.calls[1]).toMatchObject({ kind: "now", stored: { state: "absent" } });
    expect(await getPromise(network, "rec-7.1")).toBeUndefined();
  });

  it("records canonical version 4 UUIDs under the reserved name", async () => {
    const network = new SpyNetwork();

    const result = await runToSettlement(network, registryWith(identified), "rec-uuid-1", "wf");

    expect(result.type).toBe("done");
    const value = (result as { type: "done"; value: { id: string; other: string } }).value;
    expect(value.id).toMatch(UUID_V4);
    expect(value.other).toMatch(UUID_V4);
    expect(value.other).not.toBe(value.id);
    const first = await getPromise(network, "rec-uuid-1.0");
    const second = await getPromise(network, "rec-uuid-1.1");
    expect(first?.tags["workflow:fn"]).toBe("durable-nats:uuid");
    expect(second?.tags["workflow:fn"]).toBe("durable-nats:uuid");
    expect(first && defaultCodec.decode(first.value)).toBe(value.id);
    expect(second && defaultCodec.decode(second.value)).toBe(value.other);
  });

  it("returns the stored UUID on replay", async () => {
    const network = new SpyNetwork();
    const first = await runToSettlement(network, registryWith(identified), "rec-uuid-2", "wf");

    const again = await attempt(network, registryWith(identified), "rec-uuid-2", "wf");

    expect(again).toEqual(first);
  });

  it("uses the reserved UUID identity in the replay debugger", async () => {
    const network = new SpyNetwork();
    const first = await runToSettlement(network, registryWith(identified), "rec-uuid-3", "wf");
    const value = (first as { type: "done"; value: { id: string; other: string } }).value;

    const report = await replay({ network, registry: registryWith(identified), rootId: "rec-uuid-3" });

    expect(report.outcome).toMatchObject({ type: "completed", matchesStored: true });
    expect(report.calls).toEqual([
      { seq: 0, childId: "rec-uuid-3.0", kind: "uuid", fnName: "durable-nats:uuid", stored: { state: "resolved", value: value.id } },
      { seq: 1, childId: "rec-uuid-3.1", kind: "uuid", fnName: "durable-nats:uuid", stored: { state: "resolved", value: value.other } },
    ]);
    expect(UUID_NAME).toBe("durable-nats:uuid");
  });

  it("diverges when a UUID is swapped with a step", async () => {
    const network = new SpyNetwork();
    await runToSettlement(network, registryWith(identified), "rec-uuid-4", "wf");
    const swapped = registryWith(function* (ctx: Context) {
      yield* ctx.step(charge, 1);
      return "x";
    });

    const error = (await attempt(network, swapped, "rec-uuid-4", "wf").catch((e: unknown) => e)) as NondeterminismError;

    expect(error).toBeInstanceOf(NondeterminismError);
    expect(error.expected).toEqual({ kind: "function", name: "durable-nats:uuid" });
    expect(error.found).toEqual({ kind: "function", name: "charge" });
  });

  it("diverges when a step is swapped with a UUID", async () => {
    const network = new SpyNetwork();
    const v1 = registryWith(function* (ctx: Context) {
      yield* ctx.step(charge, 1);
      return "x";
    });
    await runToSettlement(network, v1, "rec-uuid-5", "wf");

    const error = (await attempt(network, registryWith(identified), "rec-uuid-5", "wf").catch((e: unknown) => e)) as NondeterminismError;

    expect(error).toBeInstanceOf(NondeterminismError);
    expect(error.found).toEqual({ kind: "function", name: "durable-nats:uuid" });
  });

  it("reports a new effect when patched code adds a UUID", async () => {
    const network = new SpyNetwork();
    const v1 = registryWith(function* (ctx: Context) {
      yield* ctx.step(charge, 1);
      return "x";
    });
    await runToSettlement(network, v1, "rec-uuid-6", "wf");
    const patched = registryWith(function* (ctx: Context) {
      yield* ctx.step(charge, 1);
      yield* ctx.uuid();
      return "x";
    });

    const report = await replay({ network, registry: patched, rootId: "rec-uuid-6" });

    expect(report.outcome).toEqual({ type: "new-effect", childId: "rec-uuid-6.1" });
    expect(report.calls[1]).toMatchObject({ kind: "uuid", stored: { state: "absent" } });
    expect(await getPromise(network, "rec-uuid-6.1")).toBeUndefined();
  });

  it.each([
    { kind: "now", workflow: function* (ctx: Context) { return yield* ctx.now(); }, winner: 123 },
    { kind: "random", workflow: function* (ctx: Context) { return yield* ctx.random(); }, winner: 0.25 },
    {
      kind: "uuid",
      workflow: function* (ctx: Context) { return yield* ctx.uuid(); },
      winner: "22222222-2222-4222-8222-222222222222",
    },
  ])("returns the retained settlement when another attempt wins the $kind race", async ({ kind, workflow, winner }) => {
    if (kind === "now") vi.spyOn(Date, "now").mockReturnValue(999);
    if (kind === "random") vi.spyOn(Math, "random").mockReturnValue(0.75);
    const rootId = `rec-race-${kind}`;
    const network = new FirstSettlementWinsNetwork(`${rootId}.0`, winner);

    const result = await runToSettlement(network, registryWith(workflow), rootId, "wf");

    expect(network.didRace).toBe(true);
    expect(result).toEqual({ type: "done", value: winner });
    const retained = await getPromise(network, `${rootId}.0`);
    expect(retained && defaultCodec.decode(retained.value)).toEqual(winner);
  });
});

describe("reserved names", () => {
  it("reject registering a function under the durable-nats prefix", () => {
    const registry = new FunctionRegistry();
    expect(() => registry.register("durable-nats:now", () => 1)).toThrow(/reserved/);
    expect(() => registry.register("durable-nats:uuid", () => 1)).toThrow(/reserved/);
    expect(() => registry.register("durable-nats:custom", () => 1)).toThrow(/reserved/);
    expect(() => registry.register("durable-nats-ok", () => 1)).not.toThrow();
  });
});
