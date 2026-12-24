import { describe, expect, it, vi } from "vitest";
import { Client, ConnectNetwork, NatsNetwork, type DurablePromise, type Network } from "../src/index.js";
import { loadJournal } from "../src/coroutine.js";
import { withLiveEngine } from "./helpers/liveHarness.ts";

describe.skipIf(process.env["DURABLE_NATS_E2E"] !== "1")("journal pages", () => {
  it("loads 34 dot-delimited children with two pages and two end probes on both transports", async (context) => {
    await withLiveEngine(context, async ({ natsUrl, httpUrl }) => {
      const group = "journal-readers";
      const client = await Client.connect({ natsUrl, httpUrl, group });
      const root = "invoice.v1";
      const timeoutAt = Date.now() + 180_000;
      try {
        for (let seq = 0; seq < 34; seq++) {
          await client.promises.create(`${root}.${seq}`, { timeoutAt, param: seq });
        }
        const transports: Network[] = [
          new ConnectNetwork(natsUrl, httpUrl, group),
          await NatsNetwork.connect({ url: natsUrl }, group),
        ];
        try {
          for (const transport of transports) {
            const reads = vi.spyOn(transport, "send");
            const cache = new Map<string, DurablePromise>();
            const journal = await loadJournal(root, transport, cache);
            expect(journal.length).toBe(34);
            expect(cache.size).toBe(34);
            expect(reads.mock.calls.map(([env]) => env.data)).toEqual([
              { id: "invoice.v1.0", journalLimit: 32 },
              { id: "invoice.v1.32", journalLimit: 32 },
              { id: "invoice.v1.34", journalLimit: 32 },
              { id: "invoice.v1.d34" },
            ]);
          }
        } finally {
          await Promise.all(transports.map((transport) => transport.close()));
        }
      } finally {
        await client.close();
      }
    });
  }, 120_000);
});
