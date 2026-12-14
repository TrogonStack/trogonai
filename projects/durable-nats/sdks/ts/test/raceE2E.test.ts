import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import {
  Client,
  Context,
  ConnectNetwork,
  FunctionRegistry,
  NetworkError,
  SETTLEMENT_SEQUENCE_CAPABILITY,
  VERSION,
  Worker,
  defaultCodec,
  publishSubject,
  replay,
  runCoroutine,
  type DurablePromise,
  type Effect,
  type Network,
  type NetworkRequestOptions,
  type RaceResult,
  type RequestEnvelope,
  type ResponseEnvelope,
} from "../src/index.js";
import {
  connect as natsConnect,
  createInbox,
  headers as natsHeaders,
} from "@nats-io/transport-node";
import { createLiveRun, type LiveEngine } from "./helpers/liveHarness.ts";

const E2E = process.env["DURABLE_NATS_E2E"] === "1";
const FUTURE = 4_000_000_000_000;

function* raceExternals(
  ctx: Context,
  firstId: unknown,
  secondId: unknown,
): Generator<Effect, RaceResult<string>, unknown> {
  return yield* ctx.race([
    ctx.external<string>(String(firstId), { timeoutAt: FUTURE }),
    ctx.external<string>(String(secondId), { timeoutAt: FUTURE }),
  ]);
}

function* raceError(
  ctx: Context,
  firstId: unknown,
  secondId: unknown,
): Generator<Effect, string, unknown> {
  try {
    yield* ctx.race([
      ctx.external<string>(String(firstId), { timeoutAt: FUTURE }),
      ctx.external<string>(String(secondId), { timeoutAt: FUTURE }),
    ]);
    return "no throw";
  } catch (error) {
    return `caught:${String(error)}`;
  }
}

function* timedWait(
  ctx: Context,
  waitId: unknown,
  deadline: unknown,
): Generator<Effect, unknown, unknown> {
  return yield* ctx.waitFor<string>(String(waitId), { timeoutAt: Number(deadline) });
}

function* raceRpc(
  ctx: Context,
  firstDelay: unknown,
  secondDelay: unknown,
  firstValue: unknown,
  secondValue: unknown,
): Generator<Effect, RaceResult<string>, unknown> {
  return yield* ctx.race([
    ctx.rpc<string>("delayed", Number(firstDelay), firstValue),
    ctx.rpc<string>("delayed", Number(secondDelay), secondValue),
  ]);
}

function* raceSleep(
  ctx: Context,
  firstMs: unknown,
  secondMs: unknown,
): Generator<Effect, RaceResult<void>, unknown> {
  return yield* ctx.race([ctx.sleep(Number(firstMs)), ctx.sleep(Number(secondMs))]);
}

async function delayed(_ctx: unknown, ms: unknown, value: unknown): Promise<unknown> {
  await new Promise<void>((resolve) => setTimeout(resolve, Number(ms)));
  return value;
}

function registerWorkflows(target: Worker | FunctionRegistry): void {
  target.register("race-externals", raceExternals);
  target.register("race-error", raceError);
  target.register("timed-wait", timedWait);
  target.register("race-rpc", raceRpc);
  target.register("race-sleep", raceSleep);
  target.register("delayed", delayed);
}

interface DebugSnapshot {
  promises: Array<{
    id: string;
    state: string;
    timeoutAt: number;
    settledAt?: number;
    settlementSeq?: number;
  }>;
  promiseTimeouts: Array<{ id: string; timeout: number }>;
  callbacks: Array<{ awaited: string; awaiter: string; origin: string }>;
}

class CrashBeforeChoiceNetwork implements Network {
  readonly capabilities = { promiseSettlementSequence: true };

  constructor(
    private readonly inner: ConnectNetwork,
    private readonly choiceId: string,
  ) {}

  send<D, R>(
    env: RequestEnvelope<D>,
    options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>> {
    if (
      env.kind === "promise.settle" &&
      (env.data as { id?: string }).id === this.choiceId
    ) {
      return Promise.reject(new NetworkError("simulated worker loss before the choice write"));
    }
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

describe.skipIf(!E2E)("race live", () => {
  const live = createLiveRun({ extraArgs: ["--debug"] });
  const group = `race-live-${Date.now()}`;
  const origin = `${group}-origin`;
  let engine: LiveEngine | undefined;
  let client: Client | undefined;
  let raw: ConnectNetwork | undefined;
  let worker: Worker | undefined;

  beforeAll(async () => {
    engine = await live.start();
    if (!engine) return;
    client = await Client.connect({
      natsUrl: engine.natsUrl,
      httpUrl: engine.httpUrl,
      group,
      origin,
    });
    raw = new ConnectNetwork(engine.natsUrl, engine.httpUrl, origin);
  }, 120_000);

  beforeEach((context) => live.skipIfUnavailable(context));

  afterAll(async () => {
    await worker?.stop();
    await raw?.close();
    await client?.close();
    await live.close();
  }, 60_000);

  async function startWorker(pid: string): Promise<void> {
    const next = await Worker.connect({
      url: engine!.natsUrl,
      group,
      pid,
      ttl: 30_000,
      origin,
    });
    registerWorkflows(next);
    await next.start();
    worker = next;
  }

  async function stopWorker(): Promise<void> {
    await worker?.stop();
    worker = undefined;
  }

  async function debugSnap(): Promise<DebugSnapshot> {
    const response = await raw!.send<Record<string, never>, DebugSnapshot>({
      kind: "debug.snap",
      head: { corrId: "", version: "" },
      data: {},
    });
    return response.data;
  }

  // Requests carry no time of their own; only an explicit tick moves the
  // engine's work to a chosen instant. The engine answers a tick with an
  // empty array, which the SDK's reply checks refuse, so the tick goes out
  // as a plain NATS message.
  async function tickTo(time: number): Promise<void> {
    const nc = await natsConnect({ servers: engine!.natsUrl });
    try {
      const inbox = createInbox();
      const reply = nc.subscribe(inbox, { max: 1, timeout: 10_000 });
      const hdrs = natsHeaders();
      hdrs.set("Workflow-Reply-To", inbox);
      nc.publish(
        publishSubject(origin),
        JSON.stringify({
          kind: "debug.tick",
          head: { corrId: `tick-${time}`, version: VERSION, "workflow:origin": origin },
          data: { time },
        }),
        { headers: hdrs },
      );
      for await (const msg of reply) {
        expect(msg.json<{ head: { status: number } }>().head.status).toBe(200);
      }
    } finally {
      await nc.close();
    }
  }

  async function settleAt(
    id: string,
    value: unknown,
    debugTime: number,
  ): Promise<DurablePromise> {
    await tickTo(debugTime);
    const response = await raw!.sendViaNats<
      { id: string; state: "resolved"; value: unknown },
      { promise: DurablePromise }
    >({
      kind: "promise.settle",
      head: { corrId: "", version: "" },
      data: { id, state: "resolved", value: defaultCodec.encode(value) },
    });
    return response.data.promise;
  }

  async function waitForPending(id: string): Promise<void> {
    await vi.waitFor(async () => {
      expect((await client!.promises.get(id)).state).toBe("pending");
    }, { timeout: 10_000 });
  }

  async function replayRoot(rootId: string): Promise<Awaited<ReturnType<typeof replay>>> {
    const registry = new FunctionRegistry();
    registerWorkflows(registry);
    return replay({ network: raw!, registry, rootId });
  }

  it("keeps the settlement-order winner when replay reads branches in reverse order", async () => {
    await startWorker("reverse-worker");
    const rootId = `${group}-reverse`;
    const firstId = `${rootId}/first`;
    const secondId = `${rootId}/second`;

    await client!.waits.resolve(secondId, "second", { timeoutAt: FUTURE });
    await client!.waits.resolve(firstId, "first", { timeoutAt: FUTURE });
    const first = await client!.promises.get(firstId);
    const second = await client!.promises.get(secondId);
    expect(second.settlementSeq).toBeLessThan(first.settlementSeq!);

    const handle = await client!.workflows.start<RaceResult<string>>(
      rootId,
      "race-externals",
      [firstId, secondId],
    );
    const result = await handle.result({ timeoutMs: 15_000 });
    expect(result).toEqual({ index: 1, promiseId: secondId, value: "second" });

    const choice = await client!.promises.get(`${rootId}.0`);
    expect(defaultCodec.decode(choice.value)).toMatchObject({
      index: 1,
      promiseId: secondId,
    });

    const report = await replayRoot(rootId);
    expect(report.outcome).toEqual({ type: "completed", value: result, matchesStored: true });
    await stopWorker();
  }, 60_000);

  it("records and replays a rejected winner", async () => {
    await startWorker("error-worker");
    const rootId = `${group}-error`;
    const firstId = `${rootId}/first`;
    const secondId = `${rootId}/second`;

    await client!.waits.reject(firstId, "denied", { timeoutAt: FUTURE });
    await client!.waits.resolve(secondId, "ok", { timeoutAt: FUTURE });

    const handle = await client!.workflows.start<string>(rootId, "race-error", [
      firstId,
      secondId,
    ]);
    await expect(handle.result({ timeoutMs: 15_000 })).resolves.toBe("caught:denied");

    const choice = await client!.promises.get(`${rootId}.0`);
    expect(defaultCodec.decode(choice.value)).toMatchObject({ index: 0, promiseId: firstId });
    const report = await replayRoot(rootId);
    expect(report.outcome).toEqual({
      type: "completed",
      value: "caught:denied",
      matchesStored: true,
    });
    await stopWorker();
  }, 60_000);

  it("rebuilds the same choice when a worker is lost after observing the branches", async () => {
    await startWorker("crash-worker");
    const rootId = `${group}-crash`;
    const firstId = `${rootId}/first`;
    const secondId = `${rootId}/second`;
    await client!.waits.resolve(secondId, "second", { timeoutAt: FUTURE });
    await client!.waits.resolve(firstId, "first", { timeoutAt: FUTURE });

    const choiceId = `${rootId}.0`;
    const crashing = new CrashBeforeChoiceNetwork(raw!, choiceId);
    const registry = new FunctionRegistry();
    const ctx = new Context({
      corrId: rootId,
      attempt: 0,
      network: crashing,
      codec: defaultCodec,
      pid: "crash-test",
      ttl: 30_000,
      group,
      registry,
    });
    await expect(
      runCoroutine(rootId, raceExternals(ctx, firstId, secondId), {
        network: crashing,
        codec: defaultCodec,
        pid: "crash-test",
        ttl: 30_000,
        group,
        registry,
      }),
    ).rejects.toThrow();

    const replacementCtx = new Context({
      corrId: rootId,
      attempt: 1,
      network: raw!,
      codec: defaultCodec,
      pid: "replacement-test",
      ttl: 30_000,
      group,
      registry,
    });
    const replaced = await runCoroutine(
      rootId,
      raceExternals(replacementCtx, firstId, secondId),
      {
        network: raw!,
        codec: defaultCodec,
        pid: "replacement-test",
        ttl: 30_000,
        group,
        registry,
        capabilities: new Set([SETTLEMENT_SEQUENCE_CAPABILITY]),
      },
    );
    expect(replaced).toEqual({
      type: "done",
      value: { index: 1, promiseId: secondId, value: "second" },
    });
    expect(defaultCodec.decode((await client!.promises.get(choiceId)).value)).toMatchObject({
      index: 1,
      promiseId: secondId,
    });
    await stopWorker();
  }, 60_000);

  it("runs child calls at fixed positions and keeps the faster child", async () => {
    await startWorker("rpc-worker");
    const rootId = `${group}-rpc`;
    const handle = await client!.workflows.start<RaceResult<string>>(rootId, "race-rpc", [
      900,
      50,
      "slow",
      "fast",
    ]);
    const result = await handle.result({ timeoutMs: 20_000 });
    expect(result).toEqual({ index: 1, promiseId: `${rootId}.2`, value: "fast" });

    const first = await client!.promises.get(`${rootId}.1`);
    const second = await client!.promises.get(`${rootId}.2`);
    expect(first.state).toBe("pending");
    expect(second.settlementSeq).toBeDefined();
    const choice = await client!.promises.get(`${rootId}.0`);
    expect(defaultCodec.decode(choice.value)).toMatchObject({ index: 1, promiseId: second.id });

    const rootBefore = await client!.workflows.get(rootId);
    await vi.waitFor(async () => {
      expect((await client!.promises.get(first.id)).state).toBe("resolved");
    }, { timeout: 10_000 });
    expect(await client!.workflows.get(rootId)).toEqual(rootBefore);

    const report = await replayRoot(rootId);
    expect(report.outcome).toEqual({ type: "completed", value: result, matchesStored: true });
    await stopWorker();
  }, 60_000);

  it("settles the losing timer after approval and keeps registrations bounded", async () => {
    await startWorker("cleanup-worker");
    const rootId = `${group}-cleanup`;
    const waitId = `${rootId}/approval`;
    const deadline = Date.now() + 20_000;
    const handle = await client!.workflows.start(rootId, "timed-wait", [waitId, deadline]);

    await waitForPending(waitId);
    await waitForPending(`${rootId}.1`);

    await settleAt(waitId, "approved", deadline - 1);
    await expect(handle.result({ timeoutMs: 15_000 })).resolves.toEqual({
      kind: "resolved",
      value: "approved",
    });

    const timer = await client!.promises.get(`${rootId}.1`);
    expect(timer.state).toBe("resolved");
    expect(timer.settledAt).toBeLessThan(deadline);
    const approval = await client!.promises.get(waitId);
    expect(timer.settlementSeq).toBeGreaterThan(approval.settlementSeq!);

    const snap = await debugSnap();
    expect(snap.promiseTimeouts.some((entry) => entry.id === timer.id)).toBe(false);
    expect(snap.callbacks.some((entry) => entry.awaiter === rootId)).toBe(false);

    const before = JSON.stringify({
      timers: snap.promiseTimeouts.length,
      callbacks: snap.callbacks.length,
    });
    await replayRoot(rootId);
    await replayRoot(rootId);
    const after = await debugSnap();
    expect(JSON.stringify({
      timers: after.promiseTimeouts.length,
      callbacks: after.callbacks.length,
    })).toBe(before);
    await stopWorker();
  }, 60_000);

  it("uses the deadline rule at D-1ms, exactly D, and D+1ms", async () => {
    await startWorker("deadline-worker");
    for (const [label, offset, expected] of [
      ["before", -1, { kind: "resolved", value: "approved" }],
      ["exact", 0, { kind: "timedOut" }],
      ["after", 1, { kind: "timedOut" }],
    ] as const) {
      const rootId = `${group}-deadline-${label}`;
      const waitId = `${rootId}/approval`;
      const deadline = Date.now() + 20_000;
      const handle = await client!.workflows.start(rootId, "timed-wait", [waitId, deadline]);
      await waitForPending(waitId);
      await waitForPending(`${rootId}.1`);

      await settleAt(waitId, "approved", deadline + offset);
      const actual = await handle.result({ timeoutMs: 15_000 });

      const timer = await client!.promises.get(`${rootId}.1`);
      const approval = await client!.promises.get(waitId);
      expect(actual, JSON.stringify({
        label,
        timerState: timer.state,
        timerSeq: timer.settlementSeq,
        timerSettledAt: timer.settledAt,
        approvalSeq: approval.settlementSeq,
        deadline,
      })).toEqual(expected);
      if (offset < 0) {
        expect(timer.settlementSeq).toBeGreaterThan(approval.settlementSeq!);
      } else {
        expect(timer.settlementSeq).toBeLessThan(approval.settlementSeq!);
        expect(timer.settledAt).toBe(deadline);
      }
    }
    await stopWorker();
  }, 90_000);

  it("leaves a late loser readable without changing the completed root", async () => {
    await startWorker("loser-worker");
    const rootId = `${group}-loser`;
    const winnerId = `${rootId}/winner`;
    const loserId = `${rootId}/loser`;
    const handle = await client!.workflows.start<RaceResult<string>>(
      rootId,
      "race-externals",
      [winnerId, loserId],
    );

    await vi.waitFor(async () => {
      const snap = await debugSnap();
      expect(snap.callbacks).toEqual(expect.arrayContaining([
        expect.objectContaining({ awaited: winnerId, awaiter: rootId }),
        expect.objectContaining({ awaited: loserId, awaiter: rootId }),
      ]));
    }, { timeout: 10_000 });

    await client!.waits.resolve(winnerId, "won", { timeoutAt: FUTURE });
    const result = await handle.result({ timeoutMs: 15_000 });
    expect(result).toEqual({ index: 0, promiseId: winnerId, value: "won" });
    const rootBefore = await client!.workflows.get(rootId);

    await client!.waits.resolve(loserId, "late", { timeoutAt: FUTURE });
    const rootAfter = await client!.workflows.get(rootId);
    expect(rootAfter).toEqual(rootBefore);
    expect((await client!.promises.get(loserId)).state).toBe("resolved");

    const snap = await debugSnap();
    expect(snap.callbacks.some((entry) => entry.awaiter === rootId)).toBe(false);
    const report = await replayRoot(rootId);
    expect(report.outcome).toEqual({ type: "completed", value: result, matchesStored: true });
    await stopWorker();
  }, 60_000);

  it("orders two timers that become due in one dispatch", async () => {
    await startWorker("timer-order-worker");
    const rootId = `${group}-timer-order`;
    const handle = await client!.workflows.start<RaceResult<void>>(rootId, "race-sleep", [
      30_000,
      10_000,
    ]);

    await vi.waitFor(async () => {
      expect((await client!.promises.get(`${rootId}.1`)).state).toBe("pending");
      expect((await client!.promises.get(`${rootId}.2`)).state).toBe("pending");
    }, { timeout: 10_000 });
    await stopWorker();

    await startWorker("timer-order-replacement");
    await tickTo(Date.now() + 60_000);
    expect((await client!.promises.get(`${rootId}.1`)).state).toBe("resolved");

    const result = await handle.result({ timeoutMs: 20_000 });
    expect(result).toEqual({ index: 1, promiseId: `${rootId}.2`, value: undefined });

    const first = await client!.promises.get(`${rootId}.1`);
    const second = await client!.promises.get(`${rootId}.2`);
    expect(second.settlementSeq).toBeLessThan(first.settlementSeq!);
    await stopWorker();
  }, 90_000);

  it("does not let a late child change a root that reached its deadline", async () => {
    await startWorker("root-deadline-worker");
    const rootId = `${group}-root-deadline`;
    const waitId = `${rootId}/wait`;
    const rootDeadline = Date.now() + 30_000;
    const handle = await client!.run<RaceResult<string>>(
      rootId,
      "race-externals",
      [waitId, `${rootId}/other`],
      { timeoutAt: rootDeadline },
    );

    await waitForPending(waitId);
    await waitForPending(`${rootId}/other`);
    await stopWorker();

    await tickTo(rootDeadline + 1);

    const expired = await client!.workflows.get(rootId);
    expect(expired.state).toBe("rejected_timedout");
    await client!.waits.resolve(waitId, "late", { timeoutAt: FUTURE });
    expect(await client!.workflows.get(rootId)).toEqual(expired);

    const snap = await debugSnap();
    expect(snap.callbacks.some((entry) => entry.awaiter === rootId)).toBe(false);
    await expect(handle.result({ timeoutMs: 5_000 })).rejects.toThrow();
  }, 60_000);
});
