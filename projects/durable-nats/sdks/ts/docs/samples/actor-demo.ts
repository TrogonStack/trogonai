import { Client } from "@durable-nats/sdk";
import { z } from "zod";

export const connection = z.object({ natsUrl: z.string(), httpUrl: z.string(), group: z.string() });
export type Connection = z.infer<typeof connection>;

// Use a fresh broker even when the caller's live test profile points at an existing one.
export async function withDemo(run: (client: Client, settings: Connection) => Promise<void>) {
  const { LiveHarness, BINARY_ENV } = await import("../../test/helpers/liveHarness.ts");
  const harness = new LiveHarness({
    env: { [BINARY_ENV]: process.env[BINARY_ENV] },
    docker: { startupTimeoutMs: 60_000 },
  });
  try {
    const { natsUrl, httpUrl, runId } = await harness.start();
    const settings = { natsUrl, httpUrl, group: runId };
    const client = await Client.connect(settings);
    try {
      await run(client, settings);
    } finally {
      await client.close();
    }
  } finally {
    await harness.close();
  }
}
