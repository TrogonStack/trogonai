import { describe, expect, it } from "vitest";

import {
  Context,
  EngineIncompatibleError,
  FunctionRegistry,
  LocalClock,
  LocalNetwork,
  NondeterminismError,
  SETTLEMENT_SEQUENCE_CAPABILITY,
  ValueDecodeError,
  defaultCodec,
  runCoroutine,
  type DurablePromise,
  type Effect,
  type Network,
  type NetworkRequestOptions,
  type PromiseSettleData,
  type RequestEnvelope,
  type ResponseEnvelope,
} from "../src/index.js";

function createRoot(network: Network, id: string): Promise<unknown> {
  return network.send({
    kind: "promise.create",
    head: { corrId: "", version: "" },
    data: {
      id,
      timeoutAt: Date.now() + 120_000,
      param: defaultCodec.encode([]),
      tags: { "workflow:fn": "raceWorkflow" },
    },
  });
}

async function getPromise(
  network: Network,
  id: string,
): Promise<DurablePromise> {
  const response = await network.send<{ id: string }, { promise: DurablePromise }>({
    kind: "promise.get",
    head: { corrId: "", version: "" },
    data: { id },
  });
  return response.data.promise;
}

async function settle(
  network: Network,
  id: string,
  state: PromiseSettleData["state"],
  value: unknown,
): Promise<DurablePromise> {
  const response = await network.send<PromiseSettleData, { promise: DurablePromise }>({
    kind: "promise.settle",
    head: { corrId: "", version: "" },
    data: { id, state, value: defaultCodec.encode(value) },
  });
  return response.data.promise;
}

async function attempt(
  network: Network,
  rootId: string,
  fn: (ctx: Context) => Generator<Effect, unknown, unknown>,
  extra: Pick<
    NonNullable<Parameters<typeof runCoroutine>[2]>,
    "capabilities" | "discoverCapabilities"
  > = {},
): Promise<Awaited<ReturnType<typeof runCoroutine>>> {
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
    ...extra,
  });
}

class PlainNetwork implements Network {
  constructor(private readonly inner: LocalNetwork) {}

  send<D, R>(
    env: RequestEnvelope<D>,
    options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>> {
    return this.inner.send<D, R>(env, options);
  }

  subscribe(subject: string, cb: (msg: Uint8Array) => void): Promise<() => void> {
    return this.inner.subscribe(subject, cb);
  }

  publish(subject: string, data: Uint8Array): Promise<void> {
    return this.inner.publish(subject, data);
  }

  close(): Promise<void> {
    return this.inner.close();
  }
}

class NoSettlementSequenceNetwork implements Network {
  readonly capabilities = { promiseSettlementSequence: false };

  constructor(private readonly inner: LocalNetwork) {}

  send<D, R>(
    env: RequestEnvelope<D>,
    options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>> {
    return this.inner.send<D, R>(env, options);
  }

  subscribe(subject: string, cb: (msg: Uint8Array) => void): Promise<() => void> {
    return this.inner.subscribe(subject, cb);
  }

  publish(subject: string, data: Uint8Array): Promise<void> {
    return this.inner.publish(subject, data);
  }

  close(): Promise<void> {
    return this.inner.close();
  }
}

describe("race", () => {
  it("chooses the branch with the lower settlement sequence when delivery is reversed", async () => {
    const network = new LocalNetwork({ clock: new LocalClock(1_000_000) });
    const rootId = "race-reverse";
    await createRoot(network, rootId);
    const workflow = function* (ctx: Context): Generator<Effect, unknown, unknown> {
      return yield* ctx.race([ctx.rpc<string>("first"), ctx.rpc<string>("second")]);
    };

    const pending = await attempt(network, rootId, workflow);
    expect(pending.type).toBe("suspended");

    const firstId = `${rootId}.1`;
    const secondId = `${rootId}.2`;
    expect((await getPromise(network, firstId)).id).toBe(firstId);
    expect((await getPromise(network, secondId)).id).toBe(secondId);

    await settle(network, secondId, "resolved", "second");
    await settle(network, firstId, "resolved", "first");

    const completed = await attempt(network, rootId, workflow);
    expect(completed).toEqual({
      type: "done",
      value: { index: 1, promiseId: secondId, value: "second" },
    });

    const choice = await getPromise(network, `${rootId}.0`);
    expect(choice.state).toBe("resolved");
    expect(defaultCodec.decode(choice.value)).toMatchObject({
      index: 1,
      promiseId: secondId,
      externalIds: [],
    });

    await expect(attempt(network, rootId, workflow)).resolves.toEqual(completed);
  });

  it("throws a rejected winner and replays the same typed outcome", async () => {
    const network = new LocalNetwork({ clock: new LocalClock(2_000_000) });
    const rootId = "race-error";
    await createRoot(network, rootId);
    const workflow = function* (ctx: Context): Generator<Effect, unknown, unknown> {
      try {
        yield* ctx.race([ctx.rpc<string>("reject"), ctx.rpc<string>("resolve")]);
        return "no throw";
      } catch (error) {
        return `caught:${String(error)}`;
      }
    };

    expect((await attempt(network, rootId, workflow)).type).toBe("suspended");
    await settle(network, `${rootId}.1`, "rejected", "denied");
    await settle(network, `${rootId}.2`, "resolved", "ok");

    const completed = await attempt(network, rootId, workflow);
    expect(completed).toEqual({ type: "done", value: "caught:denied" });
    await expect(attempt(network, rootId, workflow)).resolves.toEqual(completed);
  });

  it("detects a changed losing branch after the choice is recorded", async () => {
    const network = new LocalNetwork({ clock: new LocalClock(2_500_000) });
    const rootId = "race-loser-divergence";
    await createRoot(network, rootId);
    const original = function* (ctx: Context): Generator<Effect, unknown, unknown> {
      return yield* ctx.race([ctx.rpc<string>("first"), ctx.rpc<string>("second")]);
    };

    expect((await attempt(network, rootId, original)).type).toBe("suspended");
    await settle(network, `${rootId}.1`, "resolved", "winner");
    await settle(network, `${rootId}.2`, "resolved", "loser");
    const completed = await attempt(network, rootId, original);
    expect(completed.type).toBe("done");

    const changed = function* (ctx: Context): Generator<Effect, unknown, unknown> {
      return yield* ctx.race([ctx.rpc<string>("first"), ctx.rpc<string>("changed")]);
    };
    await expect(attempt(network, rootId, changed)).rejects.toBeInstanceOf(NondeterminismError);
  });

  it("runs a local child branch at a fixed position and replays without re-executing it", async () => {
    const network = new LocalNetwork({ clock: new LocalClock(3_000_000) });
    const rootId = "race-local";
    await createRoot(network, rootId);
    let calls = 0;
    const workflow = function* (ctx: Context): Generator<Effect, unknown, unknown> {
      return yield* ctx.race([
        ctx.step(async (_ctx: unknown, value: unknown) => {
          calls++;
          return (value as number) + 1;
        }, 1),
        ctx.rpc<string>("other"),
      ]);
    };

    const completed = await attempt(network, rootId, workflow);
    expect(completed).toEqual({
      type: "done",
      value: { index: 0, promiseId: `${rootId}.1`, value: 2 },
    });
    expect(calls).toBe(1);
    expect((await getPromise(network, `${rootId}.0`)).state).toBe("resolved");
    expect((await getPromise(network, `${rootId}.2`)).state).toBe("pending");

    await expect(attempt(network, rootId, workflow)).resolves.toEqual(completed);
    expect(calls).toBe(1);
  });

  it("returns a typed timeout and settles the losing timer after approval wins", async () => {
    const start = 4_000_000;
    const clock = new LocalClock(start);
    const network = new LocalNetwork({ clock });
    const rootId = "wait-approval";
    await createRoot(network, rootId);
    const workflow = function* (ctx: Context): Generator<Effect, unknown, unknown> {
      return yield* ctx.waitFor<string>("approval", { timeoutAt: start + 60_000 });
    };

    const pending = await attempt(network, rootId, workflow);
    expect(pending).toEqual({
      type: "suspended",
      awaiting: ["approval", `${rootId}.1`],
    });

    await settle(network, "approval", "resolved", "approved");
    const completed = await attempt(network, rootId, workflow);
    expect(completed).toEqual({
      type: "done",
      value: { kind: "resolved", value: "approved" },
    });

    const timer = await getPromise(network, `${rootId}.1`);
    expect(timer.state).toBe("resolved");
    expect(timer.settledAt).toBe(start);
    expect(timer.settlementSeq).toBeGreaterThan(1);

    const choice = await getPromise(network, `${rootId}.0`);
    expect(defaultCodec.decode(choice.value)).toMatchObject({
      index: 0,
      promiseId: "approval",
      externalIds: ["approval"],
    });

    const counts = network.resourceCountsForTest();
    await expect(attempt(network, rootId, workflow)).resolves.toEqual(completed);
    expect(network.resourceCountsForTest()).toEqual(counts);
  });

  it("lets the timer win at the deadline", async () => {
    const start = 5_000_000;
    const deadline = start + 1_000;
    const clock = new LocalClock(start);
    const network = new LocalNetwork({ clock });
    const rootId = "wait-deadline";
    await createRoot(network, rootId);
    const workflow = function* (ctx: Context): Generator<Effect, unknown, unknown> {
      return yield* ctx.waitFor<string>("late-approval", { timeoutAt: deadline });
    };

    expect((await attempt(network, rootId, workflow)).type).toBe("suspended");
    await clock.advanceTo(deadline);

    const completed = await attempt(network, rootId, workflow);
    expect(completed).toEqual({ type: "done", value: { kind: "timedOut" } });
    expect((await getPromise(network, "late-approval")).state).toBe("pending");
    const timer = await getPromise(network, `${rootId}.1`);
    expect(timer.settlementSeq).toBe(1);

    await settle(network, "late-approval", "resolved", "too late");
    await expect(attempt(network, rootId, workflow)).resolves.toEqual(completed);
  });

  it("throws a rejected external branch from a timed wait", async () => {
    const start = 5_500_000;
    const clock = new LocalClock(start);
    const network = new LocalNetwork({ clock });
    const rootId = "wait-rejected";
    await createRoot(network, rootId);
    const workflow = function* (ctx: Context): Generator<Effect, unknown, unknown> {
      try {
        yield* ctx.waitFor<string>("rejected-approval", { timeoutAt: start + 60_000 });
        return "no throw";
      } catch (error) {
        return `caught:${String(error)}`;
      }
    };

    expect((await attempt(network, rootId, workflow)).type).toBe("suspended");
    await settle(network, "rejected-approval", "rejected", "denied");
    const completed = await attempt(network, rootId, workflow);
    expect(completed).toEqual({ type: "done", value: "caught:denied" });
    await expect(attempt(network, rootId, workflow)).resolves.toEqual(completed);
  });

  it("rejects a race branch without a finite timeout before creating a choice", async () => {
    const network = new LocalNetwork({ clock: new LocalClock(6_000_000) });
    const rootId = "race-unbounded";
    await createRoot(network, rootId);
    const workflow = function* (ctx: Context): Generator<Effect, unknown, unknown> {
      return yield* ctx.race([ctx.external("unbounded")]);
    };

    await expect(attempt(network, rootId, workflow)).rejects.toThrow(/finite timeout/);
    await expect(getPromise(network, `${rootId}.0`)).rejects.toMatchObject({ status: 404 });
  });

  it("fails with the typed capability error before creating anything", async () => {
    const inner = new LocalNetwork({ clock: new LocalClock(7_000_000) });
    const network = new NoSettlementSequenceNetwork(inner);
    const rootId = "race-capability";
    await createRoot(network, rootId);
    const workflow = function* (ctx: Context): Generator<Effect, unknown, unknown> {
      return yield* ctx.race([ctx.rpc<string>("branch")]);
    };

    const failure = await attempt(network, rootId, workflow).catch((error: unknown) => error);
    expect(failure).toBeInstanceOf(EngineIncompatibleError);
    expect((failure as EngineIncompatibleError).missingCapabilities).toEqual([
      SETTLEMENT_SEQUENCE_CAPABILITY,
    ]);
    await expect(getPromise(network, `${rootId}.0`)).rejects.toMatchObject({ status: 404 });
  });

  it("uses the engine capabilities reported at admission when the network reports none", async () => {
    const network = new PlainNetwork(new LocalNetwork({ clock: new LocalClock(7_500_000) }));
    const workflow = function* (ctx: Context): Generator<Effect, unknown, unknown> {
      return yield* ctx.race([ctx.rpc<string>("branch")]);
    };

    const missingRoot = "race-engine-capability-missing";
    await createRoot(network, missingRoot);
    const failure = await attempt(network, missingRoot, workflow, {
      capabilities: new Set<string>(),
    }).catch((error: unknown) => error);
    expect(failure).toBeInstanceOf(EngineIncompatibleError);
    await expect(getPromise(network, `${missingRoot}.0`)).rejects.toMatchObject({ status: 404 });

    const reportedRoot = "race-engine-capability-reported";
    await createRoot(network, reportedRoot);
    await expect(
      attempt(network, reportedRoot, workflow, {
        capabilities: new Set([SETTLEMENT_SEQUENCE_CAPABILITY]),
      }),
    ).resolves.toMatchObject({ type: "suspended" });

    const discoveredRoot = "race-engine-capability-discovered";
    await createRoot(network, discoveredRoot);
    await expect(
      attempt(network, discoveredRoot, workflow, {
        discoverCapabilities: async () => new Set([SETTLEMENT_SEQUENCE_CAPABILITY]),
      }),
    ).resolves.toMatchObject({ type: "suspended" });
  });

  it("rejects a recorded choice that names a branch the race no longer has", async () => {
    const network = new LocalNetwork({ clock: new LocalClock(8_000_000) });
    const rootId = "race-choice-out-of-range";
    await createRoot(network, rootId);
    const original = function* (ctx: Context): Generator<Effect, unknown, unknown> {
      return yield* ctx.race([ctx.rpc<string>("first"), ctx.rpc<string>("second")]);
    };

    expect((await attempt(network, rootId, original)).type).toBe("suspended");
    await settle(network, `${rootId}.2`, "resolved", "second");
    expect((await attempt(network, rootId, original)).type).toBe("done");

    const shrunk = function* (ctx: Context): Generator<Effect, unknown, unknown> {
      return yield* ctx.race([ctx.rpc<string>("first")]);
    };
    const failure = await attempt(network, rootId, shrunk).catch((error: unknown) => error);
    expect(failure).toBeInstanceOf(ValueDecodeError);
    expect(String((failure as Error).cause ?? failure)).toMatch(/names branch 1 of 1/);
  });
});
