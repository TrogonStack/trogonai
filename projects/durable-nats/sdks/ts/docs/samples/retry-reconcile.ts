/**
 * Mirrors docs/retries.md § "Reconcile provider state before retrying".
 * Run: node --experimental-transform-types docs/samples/retry-reconcile.ts
 */
import { Client } from "@durable-nats/sdk";
import type { Context } from "@durable-nats/sdk";

class TimeoutError extends Error {
  constructor() {
    super("provider timed out");
    this.name = "TimeoutError";
  }
}

class DemoProvider {
  private readonly receipts = new Map<string, string>();

  async charge(orderId: string, options: { idempotencyKey: string }): Promise<string> {
    const { idempotencyKey: key } = options;
    const existing = this.receipts.get(key);
    if (existing !== undefined) return existing;
    const receipt = `receipt:${orderId}`;
    this.receipts.set(key, receipt);
    throw new TimeoutError();
  }

  async lookup(key: string): Promise<string | undefined> {
    return this.receipts.get(key);
  }
}

const provider = new DemoProvider();

export async function chargeOnce(
  _ctx: Context,
  orderId: unknown,
  key: unknown,
): Promise<string> {
  try {
    return await provider.charge(String(orderId), { idempotencyKey: String(key) });
  } catch (error) {
    if (!(error instanceof TimeoutError)) throw error;
    const existing = await provider.lookup(String(key));
    if (existing !== undefined) return existing;
    throw error;
  }
}

export function* checkout(ctx: Context, orderId: unknown) {
  const key = `${ctx.corrId}/charge`;
  const receipt = (yield* ctx.step(chargeOnce, orderId, key)) as string;
  return receipt;
}

const client = Client.local({ group: "retry-reconcile" });
client.register("checkout", checkout);
const handle = await client.workflows.start("retry-reconcile-order", "checkout", ["order-1"]);
const result = await handle.result();
process.stdout.write(`${result}\n`);
await client.close();
