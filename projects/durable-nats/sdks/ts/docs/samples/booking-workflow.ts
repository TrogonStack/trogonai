/**
 * Mirrors docs/workflows.md § "Undoing completed steps".
 * Run: node --experimental-transform-types docs/samples/booking-workflow.ts
 */
import { Client, InterruptedError, Never } from "@durable-nats/sdk";
import type { Context } from "@durable-nats/sdk";

class DemoProvider {
  readonly calls: string[] = [];

  private readonly reservations = new Map<string, string>();
  private readonly charges = new Map<string, "charged" | "declined">();
  private readonly releases = new Set<string>();

  reserve(key: string, seat: string): string {
    const existing = this.reservations.get(key);
    if (existing !== undefined) return existing;
    this.calls.push(`reserve ${key}`);
    this.reservations.set(key, seat);
    return seat;
  }

  charge(key: string, card: string): string {
    const existing = this.charges.get(key);
    if (existing !== undefined) {
      if (existing === "charged") return `receipt:${key}`;
      throw new Error("card declined");
    }
    this.calls.push(`charge ${key}`);
    if (card.startsWith("4000")) {
      this.charges.set(key, "declined");
      throw new Error("card declined");
    }
    this.charges.set(key, "charged");
    return `receipt:${key}`;
  }

  release(key: string): void {
    if (this.releases.has(key)) return;
    this.calls.push(`release ${key}`);
    this.releases.add(key);
  }

  charged(key: string): boolean {
    return this.charges.get(key) === "charged";
  }
}

const provider = new DemoProvider();

interface ReserveRequest {
  key: string;
  seat: string;
}

interface ChargeRequest {
  key: string;
  seat: string;
  card: string;
}

interface ReleaseRequest {
  key: string;
  seat: string;
}

async function reserveSeat(_ctx: Context, request: unknown): Promise<string> {
  const { key, seat } = request as ReserveRequest;
  return provider.reserve(key, seat);
}

async function chargeCard(_ctx: Context, request: unknown): Promise<string> {
  const { key, card } = request as ChargeRequest;
  return provider.charge(key, card);
}

async function releaseSeat(_ctx: Context, request: unknown): Promise<void> {
  const { key } = request as ReleaseRequest;
  provider.release(key);
}

async function reconcileCharge(_ctx: Context, request: unknown): Promise<boolean> {
  const { key } = request as { key: string };
  return provider.charged(key);
}

function* bookingWorkflow(ctx: Context, input: unknown) {
  const { seat, card } = input as { seat: string; card: string };
  // The run ID plus the step name is stable across replays, so the provider
  // can deduplicate an effect that a crashed worker may already have sent.
  const reserveKey = `${ctx.corrId}/reserve`;
  const chargeKey = `${ctx.corrId}/charge`;
  const releaseKey = `${ctx.corrId}/release`;

  const reservedSeat = yield* ctx.step<string>(reserveSeat, {
    key: reserveKey,
    seat,
  });
  try {
    const receipt = yield* ctx.step<string>(chargeCard, {
      key: chargeKey,
      seat: reservedSeat,
      card,
    });
    return { status: "booked", seat: reservedSeat, receipt };
  } catch (err) {
    if (err instanceof InterruptedError) {
      // The charge may have reached the provider before the worker died, so
      // ask the provider by key instead of charging again or assuming failure.
      const charged = yield* ctx.step<boolean>(reconcileCharge, {
        key: chargeKey,
      });
      if (charged) {
        return { status: "booked", seat: reservedSeat, reconciled: true };
      }
    }
    yield* ctx.step<void>(releaseSeat, { key: releaseKey, seat: reservedSeat });
    return { status: "cancelled", seat: reservedSeat, seatReleased: true };
  }
}

const client = Client.local({ group: "booking-sample" });

client.register("reserveSeat", reserveSeat, { retry: new Never() });
client.register("chargeCard", chargeCard, {
  // The SDK cannot know the provider deduplicates by key, so an interrupted
  // charge must be reconciled instead of blindly run a second time.
  idempotent: false,
  retry: new Never(),
});
client.register("releaseSeat", releaseSeat, { retry: new Never() });
client.register("reconcileCharge", reconcileCharge, { retry: new Never() });
client.register("booking", bookingWorkflow, { retry: new Never() });

const approved = await client.workflows.start("booking-approved", "booking", [
  { seat: "12A", card: "4242" },
]);
process.stdout.write(`approved: ${JSON.stringify(await approved.result())}\n`);

const declined = await client.workflows.start("booking-declined", "booking", [
  { seat: "14C", card: "4000" },
]);
process.stdout.write(`declined: ${JSON.stringify(await declined.result())}\n`);
process.stdout.write(`provider calls: ${provider.calls.join(", ")}\n`);

await client.close();
