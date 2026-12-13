/**
 * Mirrors docs/compensation.md. Run with:
 * node --experimental-transform-types docs/samples/booking-compensation.ts
 */
import {
  Client,
  CompensationPlan,
  Never,
  type CompensationRunResult,
  type Context,
} from "@durable-nats/sdk";

class DemoProvider {
  readonly calls: string[] = [];
  private readonly reservations = new Map<string, string>();
  private readonly releases = new Set<string>();

  reserve(key: string, seat: string): string {
    const existing = this.reservations.get(key);
    if (existing !== undefined) return existing;
    this.calls.push(`reserve ${key}`);
    this.reservations.set(key, seat);
    return seat;
  }

  charge(key: string, card: string): string {
    this.calls.push(`charge ${key}`);
    if (card.startsWith("4000")) throw new Error("card declined");
    return `receipt:${key}`;
  }

  release(key: string): void {
    if (this.releases.has(key)) return;
    this.calls.push(`release ${key}`);
    this.releases.add(key);
  }
}

const provider = new DemoProvider();

interface ReserveRequest {
  key: string;
  seat: string;
}

interface ChargeRequest {
  key: string;
  card: string;
}

interface ReleaseRequest {
  key: string;
}

async function reserveSeat(
  _ctx: Context,
  request: unknown,
): Promise<string> {
  const { key, seat } = request as ReserveRequest;
  return provider.reserve(key, seat);
}

async function chargeCard(
  _ctx: Context,
  request: unknown,
): Promise<string> {
  const { key, card } = request as ChargeRequest;
  return provider.charge(key, card);
}

async function releaseSeat(
  _ctx: Context,
  request: unknown,
): Promise<void> {
  const { key } = request as ReleaseRequest;
  provider.release(key);
}

function* bookingWorkflow(ctx: Context, input: unknown) {
  const { seat, card } = input as { seat: string; card: string };
  const reserveKey = `${ctx.corrId}/reserve`;
  const chargeKey = `${ctx.corrId}/charge`;
  const releaseKey = `${ctx.corrId}/release`;

  const reserveChildId = ctx.nextChildId();
  const reservedSeat = yield* ctx.step<string>(reserveSeat, {
    key: reserveKey,
    seat,
  });
  const chargeChildId = ctx.nextChildId();
  try {
    const receipt = yield* ctx.step<string>(chargeCard, {
      key: chargeKey,
      card,
    });
    return { status: "booked", seat: reservedSeat, receipt };
  } catch (failure) {
    const plan = CompensationPlan.empty().add({
      actionKey: "release",
      targetChildId: reserveChildId,
      run: releaseSeat,
      args: [{ key: releaseKey }],
      evidence: "inventory reservation released",
    });
    const compensation: CompensationRunResult = yield* ctx.compensate(plan, {
      failure,
      failureChildId: chargeChildId,
    });
    return {
      status: "cancelled",
      seat: reservedSeat,
      compensation: compensation.status,
    };
  }
}

const client = Client.local({ group: "booking-compensation-sample" });

client.register("reserveSeat", reserveSeat, { retry: new Never() });
client.register("chargeCard", chargeCard, {
  idempotent: false,
  retry: new Never(),
});
client.register("releaseSeat", releaseSeat, { retry: new Never() });
client.register("booking", bookingWorkflow, { retry: new Never() });

const approved = await client.workflows.start(
  "booking-approved",
  "booking",
  [{ seat: "12A", card: "4242" }],
);
process.stdout.write(`approved: ${JSON.stringify(await approved.result())}\n`);

const declined = await client.workflows.start(
  "booking-declined",
  "booking",
  [{ seat: "14C", card: "4000" }],
);
try {
  await declined.result();
} catch {
  // The root keeps the original billing failure after compensation.
}

const record = await client.getCompensation("booking-declined");
process.stdout.write(
  `compensation: ${record.record.outcome}, ` +
    `${record.record.actions.map((action) => action.outcome).join(",")}\n`,
);
process.stdout.write(`provider calls: ${provider.calls.join(", ")}\n`);

await client.close();
