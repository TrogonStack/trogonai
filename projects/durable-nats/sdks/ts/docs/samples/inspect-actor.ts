import type { ActorClient } from "@durable-nats/sdk";
import { z } from "zod";

const id = z.string().min(1);
const count = z.uint32();
export const page = z.object({
  name: id, key: id, nextSequence: count.optional(),
  entries: z.array(z.object({
    sequence: count, invocationId: id, method: id, status: id,
    attempt: count, maxAttempts: count, checkpointIndex: count,
    waitId: id.optional(), child: z.object({ name: id, key: id, invocationId: id }).optional(),
    pendingInstructions: count, leaseExpirations: count,
  })),
});

export async function inspectActor(actor: ActorClient) {
  const report = page.parse(await actor.inspect());
  for (const entry of report.entries) {
    const wait = entry.child
      ? ` for ${entry.child.name}/${entry.child.key}/${entry.child.invocationId}`
      : entry.waitId ? ` for ${entry.waitId}` : "";
    const label = `${report.name}/${report.key} [${entry.sequence}] ${entry.invocationId}`;
    const progress = `attempt ${entry.attempt}, checkpoint ${entry.checkpointIndex}`;
    const recovery = `pending instructions ${entry.pendingInstructions}, expired leases ${entry.leaseExpirations}`;
    process.stdout.write(`  ${label}  ${entry.status}${wait}  (${progress}, ${recovery})\n`);
  }
  return report.entries;
}

if (import.meta.main) {
  const { Client } = await import("@durable-nats/sdk");
  const [origin, name, key, cursor, size] = z.tuple([
    id, id, id, z.string().optional(), z.string().optional(),
  ]).parse(process.argv.slice(2));
  const afterSequence = z.coerce.number().pipe(count).parse(cursor ?? 0);
  const limit = z.coerce.number().int().min(1).max(100).parse(size ?? 50);
  const client = await Client.connect({
    group: origin,
    natsUrl: process.env.DURABLE_NATS_URL ?? "nats://127.0.0.1:4222",
    httpUrl: process.env.DURABLE_NATS_HTTP_URL ?? "http://127.0.0.1:8080",
  });
  try {
    const report = page.parse(await client.actor(name, key).inspect({ afterSequence, limit }));
    process.stdout.write(JSON.stringify(report) + "\n");
  } finally {
    await client.close();
  }
}
