/**
 * bookingCompensation.test.ts
 *
 * Undoing completed work when a later step fails: reserve a seat, charge a
 * card, and release the seat when the charge is rejected. Each case runs
 * offline against LocalNetwork. A replacement worker is a fresh engine
 * attempt over the same durable journal, so replay is exercised without
 * timing or a broker.
 */

import { beforeEach, describe, expect, it } from "vitest";
import {
  Context,
  FunctionRegistry,
  InfrastructureError,
  InterruptedError,
  Never,
  NetworkError,
} from "../src/index.js";
import { defaultCodec } from "../src/codec.js";
import {
  SpyNetwork,
  attempt,
  createPromise,
  getPromise,
  runToSettlement,
  settlePromise,
  type Workflow,
} from "./helpers/replayHarness.js";

interface ChargeReceipt {
  readonly receipt: string;
}

class BookingProvider {
  readonly reserveCalls: string[] = [];
  readonly chargeCalls: string[] = [];
  readonly releaseCalls: string[] = [];
  readonly reconcileCalls: string[] = [];
  readonly events: string[] = [];
  // Every step body run, recorded before the provider deduplicates by key, so
  // a step the engine re-executes on replay shows up even when the provider
  // would have hidden the repeat.
  readonly invocations: string[] = [];
  chargeOutcome: "charged" | "declined" = "charged";

  private readonly reservations = new Map<string, string>();
  private readonly charges = new Map<string, "charged" | "declined">();
  private readonly releases = new Set<string>();
  private readonly receipts = new Map<string, string>();

  reserve(key: string): string {
    const existing = this.reservations.get(key);
    if (existing !== undefined) return existing;
    this.reserveCalls.push(key);
    this.events.push("reserve");
    this.reservations.set(key, "12A");
    return "12A";
  }

  charge(key: string): ChargeReceipt {
    const existing = this.charges.get(key);
    if (existing !== undefined) {
      if (existing === "charged") {
        return { receipt: this.receipts.get(key) ?? `receipt:${key}` };
      }
      throw new Error("card declined");
    }
    this.chargeCalls.push(key);
    this.events.push("charge");
    this.charges.set(key, this.chargeOutcome);
    if (this.chargeOutcome === "declined") throw new Error("card declined");
    const receipt = `receipt:${key}`;
    this.receipts.set(key, receipt);
    return { receipt };
  }

  release(key: string): void {
    if (this.releases.has(key)) return;
    this.releaseCalls.push(key);
    this.events.push("release");
    this.releases.add(key);
  }

  reconcile(key: string): boolean {
    this.reconcileCalls.push(key);
    this.events.push("reconcile");
    return this.charges.get(key) === "charged";
  }

  recordCharge(key: string, outcome: "charged" | "declined"): void {
    this.charges.set(key, outcome);
    if (outcome === "charged") this.receipts.set(key, `receipt:${key}`);
  }
}

let provider = new BookingProvider();

async function reserveSeat(_ctx: Context, key: unknown): Promise<string> {
  provider.invocations.push("reserve");
  return provider.reserve(String(key));
}

async function chargeCard(_ctx: Context, request: unknown): Promise<ChargeReceipt> {
  provider.invocations.push("charge");
  const { key } = request as { key: string };
  return provider.charge(key);
}

async function releaseSeat(_ctx: Context, request: unknown): Promise<void> {
  provider.invocations.push("release");
  const { key } = request as { key: string };
  provider.release(key);
}

async function reconcileCharge(_ctx: Context, request: unknown): Promise<boolean> {
  const { key } = request as { key: string };
  return provider.reconcile(key);
}

function* bookingWorkflow(ctx: Context, input: unknown) {
  const { card } = input as { card: string };
  const reserveKey = `${ctx.corrId}/reserve`;
  const chargeKey = `${ctx.corrId}/charge`;
  const releaseKey = `${ctx.corrId}/release`;

  const seat = yield* ctx.step<string>(reserveSeat, reserveKey);
  try {
    const receipt = yield* ctx.step<ChargeReceipt>(chargeCard, {
      key: chargeKey,
      seat,
      card,
    });
    return { status: "booked", seat, receipt: receipt.receipt };
  } catch (err) {
    if (err instanceof InterruptedError) {
      const charged = yield* ctx.step<boolean>(reconcileCharge, { key: chargeKey });
      if (charged) {
        return { status: "booked", seat, reconciled: true };
      }
    }
    yield* ctx.step<void>(releaseSeat, { key: releaseKey, seat });
    return { status: "cancelled", seat, seatReleased: true };
  }
}

interface RegistryEntry {
  fn: unknown;
  idempotent?: boolean;
}

function registryWith(
  entries: Record<string, RegistryEntry>,
): FunctionRegistry {
  const registry = new FunctionRegistry();
  for (const [name, { fn, idempotent }] of Object.entries(entries)) {
    registry.register(name, fn as (...args: unknown[]) => unknown, {
      retry: new Never(),
      ...(idempotent === undefined ? {} : { idempotent }),
    });
  }
  return registry;
}

function bookingRegistry(options: { chargeIdempotent?: boolean } = {}): FunctionRegistry {
  return registryWith({
    booking: { fn: bookingWorkflow as Workflow },
    reserveSeat: { fn: reserveSeat },
    chargeCard: { fn: chargeCard, idempotent: options.chargeIdempotent ?? true },
    releaseSeat: { fn: releaseSeat },
    reconcileCharge: { fn: reconcileCharge },
  });
}

async function seedInterruptedCharge(
  network: SpyNetwork,
  runId: string,
): Promise<void> {
  await createPromise(
    network,
    runId,
    { "workflow:fn": "booking", "workflow:invoke": "booking" },
    defaultCodec.encode([{ card: "4242" }]),
  );
  await createPromise(network, `${runId}.0`, {
    "workflow:scope": "local",
    "workflow:branch": runId,
    "workflow:parent": runId,
    "workflow:fn": "reserveSeat",
    "workflow:invoke": "reserveSeat",
  });
  await settlePromise(
    network,
    `${runId}.0`,
    "resolved",
    defaultCodec.encode("12A"),
  );
  await createPromise(network, `${runId}.1`, {
    "workflow:scope": "local",
    "workflow:branch": runId,
    "workflow:parent": runId,
    "workflow:fn": "chargeCard",
    "workflow:invoke": "chargeCard",
  });
}

beforeEach(() => {
  provider = new BookingProvider();
});

describe("booking compensation", () => {
  it("completes the booking without releasing when the charge succeeds", async () => {
    const network = new SpyNetwork();
    const runId = "booking-success";

    const result = await runToSettlement(
      network,
      bookingRegistry(),
      runId,
      "booking",
      [{ card: "4242" }],
    );

    expect(result).toEqual({
      type: "done",
      value: {
        status: "booked",
        seat: "12A",
        receipt: `receipt:${runId}/charge`,
      },
    });
    expect(provider.reserveCalls).toEqual([`${runId}/reserve`]);
    expect(provider.chargeCalls).toEqual([`${runId}/charge`]);
    expect(provider.releaseCalls).toEqual([]);
    expect(provider.events).toEqual(["reserve", "charge"]);
  });

  it("releases exactly once after a rejected charge and completes as cancelled", async () => {
    const network = new SpyNetwork();
    const runId = "booking-declined";
    provider.chargeOutcome = "declined";

    const result = await runToSettlement(
      network,
      bookingRegistry(),
      runId,
      "booking",
      [{ card: "4242" }],
    );

    expect(result).toEqual({
      type: "done",
      value: { status: "cancelled", seat: "12A", seatReleased: true },
    });
    expect(provider.chargeCalls).toEqual([`${runId}/charge`]);
    expect(provider.releaseCalls).toEqual([`${runId}/release`]);
    expect(provider.events).toEqual(["reserve", "charge", "release"]);
  });

  it("a replacement worker replays after a crash before the release settles without repeating earlier steps", async () => {
    const network = new SpyNetwork();
    const runId = "booking-crash-before-release";
    provider.chargeOutcome = "declined";
    let crash = true;
    network.intercept((env) => {
      const id = (env.data as { id?: string }).id;
      if (crash && env.kind === "promise.create" && id === `${runId}.2`) {
        throw new NetworkError("worker lost before release");
      }
      return undefined;
    });

    const first = await attempt(
      network,
      bookingRegistry(),
      runId,
      "booking",
      [{ card: "4242" }],
    ).catch((error: unknown) => error);
    expect(first).toBeInstanceOf(InfrastructureError);
    expect(provider.reserveCalls).toEqual([`${runId}/reserve`]);
    expect(provider.chargeCalls).toEqual([`${runId}/charge`]);
    expect(provider.releaseCalls).toEqual([]);
    expect((await getPromise(network, `${runId}.1`))?.state).toBe("rejected");
    expect(await getPromise(network, `${runId}.2`)).toBeUndefined();

    crash = false;
    const replacement = await runToSettlement(
      network,
      bookingRegistry(),
      runId,
      "booking",
      [{ card: "4242" }],
    );

    expect(replacement).toEqual({
      type: "done",
      value: { status: "cancelled", seat: "12A", seatReleased: true },
    });
    expect(provider.reserveCalls).toEqual([`${runId}/reserve`]);
    expect(provider.chargeCalls).toEqual([`${runId}/charge`]);
    expect(provider.releaseCalls).toEqual([`${runId}/release`]);
    expect(provider.invocations).toEqual(["reserve", "charge", "release"]);
    expect(provider.events).toEqual(["reserve", "charge", "release"]);
  });

  it("a replacement worker does not repeat a release that settled before the run completed", async () => {
    const network = new SpyNetwork();
    const runId = "booking-crash-after-release";
    provider.chargeOutcome = "declined";
    let crash = true;
    network.intercept((env) => {
      const id = (env.data as { id?: string }).id;
      if (crash && env.kind === "promise.settle" && id === runId) {
        throw new NetworkError("worker lost before completion");
      }
      return undefined;
    });

    const first = await runToSettlement(
      network,
      bookingRegistry(),
      runId,
      "booking",
      [{ card: "4242" }],
    ).catch((error: unknown) => error);
    expect(first).toBeInstanceOf(NetworkError);
    expect(provider.releaseCalls).toEqual([`${runId}/release`]);
    expect((await getPromise(network, `${runId}.2`))?.state).toBe("resolved");
    expect((await getPromise(network, runId))?.state).toBe("pending");

    crash = false;
    const replacement = await runToSettlement(
      network,
      bookingRegistry(),
      runId,
      "booking",
      [{ card: "4242" }],
    );

    expect(replacement).toEqual({
      type: "done",
      value: { status: "cancelled", seat: "12A", seatReleased: true },
    });
    expect(provider.reserveCalls).toEqual([`${runId}/reserve`]);
    expect(provider.chargeCalls).toEqual([`${runId}/charge`]);
    expect(provider.releaseCalls).toEqual([`${runId}/release`]);
    expect(provider.invocations).toEqual(["reserve", "charge", "release"]);
    expect(provider.events).toEqual(["reserve", "charge", "release"]);
  });

  it("reconciles an interrupted charge and keeps the booking when the provider charged", async () => {
    const network = new SpyNetwork();
    const runId = "booking-interrupted-charged";
    const chargeKey = `${runId}/charge`;
    provider.recordCharge(chargeKey, "charged");
    await seedInterruptedCharge(network, runId);

    const result = await runToSettlement(
      network,
      bookingRegistry({ chargeIdempotent: false }),
      runId,
      "booking",
      [{ card: "4242" }],
    );

    expect(result).toEqual({
      type: "done",
      value: { status: "booked", seat: "12A", reconciled: true },
    });
    expect(provider.chargeCalls).toEqual([]);
    expect(provider.reconcileCalls).toEqual([chargeKey]);
    expect(provider.releaseCalls).toEqual([]);
    expect(provider.events).toEqual(["reconcile"]);
  });

  it("reconciles an interrupted charge and releases when the provider did not charge", async () => {
    const network = new SpyNetwork();
    const runId = "booking-interrupted-not-charged";
    const chargeKey = `${runId}/charge`;
    await seedInterruptedCharge(network, runId);

    const result = await runToSettlement(
      network,
      bookingRegistry({ chargeIdempotent: false }),
      runId,
      "booking",
      [{ card: "4242" }],
    );

    expect(result).toEqual({
      type: "done",
      value: { status: "cancelled", seat: "12A", seatReleased: true },
    });
    expect(provider.chargeCalls).toEqual([]);
    expect(provider.reconcileCalls).toEqual([chargeKey]);
    expect(provider.releaseCalls).toEqual([`${runId}/release`]);
    expect(provider.events).toEqual(["reconcile", "release"]);
  });

  it("does not treat a detached child as cleanup", async () => {
    const network = new SpyNetwork();
    const runId = "booking-detached-cleanup";
    provider.chargeOutcome = "declined";
    const registry = registryWith({
      booking: {
        fn: function* (ctx: Context) {
          const seat = yield* ctx.step<string>(reserveSeat, `${ctx.corrId}/reserve`);
          try {
            yield* ctx.step(chargeCard, {
              key: `${ctx.corrId}/charge`,
              seat,
              card: "4242",
            });
            return { status: "booked", seat };
          } catch {
            yield* ctx.detached("releaseSeat", {
              key: `${ctx.corrId}/release`,
              seat,
            });
            return { status: "cancelled", seat, seatReleased: false };
          }
        } as Workflow,
      },
      reserveSeat: { fn: reserveSeat },
      chargeCard: { fn: chargeCard },
      releaseSeat: { fn: releaseSeat },
    });

    const result = await runToSettlement(network, registry, runId, "booking", []);

    expect(result).toEqual({
      type: "done",
      value: { status: "cancelled", seat: "12A", seatReleased: false },
    });
    expect(provider.releaseCalls).toEqual([]);
    const detached = await getPromise(network, `${runId}.d2`);
    expect(detached?.state).toBe("pending");
  });
});

describe("cleanup in a finally block", () => {
  function* finallyWorkflow(ctx: Context) {
    try {
      const seat = yield* ctx.step<string>(reserveSeat, `${ctx.corrId}/reserve`);
      yield* ctx.step(chargeCard, {
        key: `${ctx.corrId}/charge`,
        seat,
        card: "4242",
      });
      return { status: "booked", seat };
    } finally {
      yield* ctx.step(releaseSeat, {
        key: `${ctx.corrId}/release`,
        seat: "12A",
      });
    }
  }

  function finallyRegistry(): FunctionRegistry {
    return registryWith({
      finallyBooking: { fn: finallyWorkflow as Workflow },
      reserveSeat: { fn: reserveSeat },
      chargeCard: { fn: chargeCard },
      releaseSeat: { fn: releaseSeat },
    });
  }

  it("runs the recorded step on success too, unlike a catch", async () => {
    const network = new SpyNetwork();
    const runId = "finally-success";

    const first = await runToSettlement(
      network,
      finallyRegistry(),
      runId,
      "finallyBooking",
      [],
    );
    expect(first).toEqual({
      type: "done",
      value: { status: "booked", seat: "12A" },
    });
    expect(provider.releaseCalls).toEqual([`${runId}/release`]);

    const replay = await runToSettlement(
      network,
      finallyRegistry(),
      runId,
      "finallyBooking",
      [],
    );
    expect(replay).toEqual(first);
    expect(provider.releaseCalls).toEqual([`${runId}/release`]);
    expect(provider.events).toEqual(["reserve", "charge", "release"]);
  });

  it("records and replays the finally step after a suspension", async () => {
    const network = new SpyNetwork();
    const runId = "finally-suspension";
    const registry = registryWith({
      finallySuspension: {
        fn: function* (ctx: Context) {
          try {
            yield* ctx.step<string>(reserveSeat, `${ctx.corrId}/reserve`);
            yield* ctx.sleep(60_000);
            throw new Error("stop");
          } finally {
            yield* ctx.step(releaseSeat, {
              key: `${ctx.corrId}/release`,
              seat: "12A",
            });
          }
        } as Workflow,
      },
      reserveSeat: { fn: reserveSeat },
      releaseSeat: { fn: releaseSeat },
    });

    const suspended = await attempt(
      network,
      registry,
      runId,
      "finallySuspension",
      [],
    );
    expect(suspended).toEqual({ type: "suspended", awaiting: [`${runId}.1`] });
    expect(provider.releaseCalls).toEqual([]);

    await settlePromise(
      network,
      `${runId}.1`,
      "resolved",
      defaultCodec.encode(null),
    );
    const replay = await runToSettlement(
      network,
      registry,
      runId,
      "finallySuspension",
      [],
    );

    expect(replay.type).toBe("error");
    expect(provider.releaseCalls).toEqual([`${runId}/release`]);

    const again = await runToSettlement(
      network,
      registry,
      runId,
      "finallySuspension",
      [],
    );
    expect(again.type).toBe("error");
    expect(provider.releaseCalls).toEqual([`${runId}/release`]);
  });
});
