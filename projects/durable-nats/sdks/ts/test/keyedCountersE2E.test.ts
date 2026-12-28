import { randomUUID } from "node:crypto";
import { describe, expect, it } from "vitest";
import { Client, KeyedCounters, ObjectCommandConflictError } from "../src/index.js";
import { withLiveEngine } from "./helpers/liveHarness.ts";

describe.skipIf(process.env["DURABLE_NATS_E2E"] !== "1")("keyed counters", () => {
  it("serializes writers and replays archived increments after reconnect", async context => {
    await withLiveEngine(context, async ({ natsUrl, httpUrl }) => {
      const connect = () => Client.connect({ natsUrl, httpUrl, group: "counter", origin });
      const origin = randomUUID();
      const client = await connect();
      const peer = await connect();
      const a = new KeyedCounters(client, "visits", 10);
      const b = new KeyedCounters(peer, "visits", 10);
      try {
        await a.initialize("e-0");
        expect(await b.read("e-0")).toEqual(Array(10).fill(0n));
        expect(await Promise.all([a, b].map(c => c.increment("e-0", 1, 2n, "a")))).toEqual([2n, 2n]);
        const results = await Promise.all(Array.from({ length: 6 }, (_, i) =>
          (i % 2 ? a : b).increment("e-0", 1, 1n, String(i))));
        expect(results.sort()).toEqual([3n, 4n, 5n, 6n, 7n, 8n]);
        expect(await b.increment("e-1", 1, 3n, "a")).toBe(3n);
        await a.initialize("e-0");
        await expect(a.increment("e-0", 2, 2n, "a")).rejects.toThrow(ObjectCommandConflictError);
        // Keep an older result readable past the ordinary object's 128-receipt window.
        for (let i = 0; i < 130; i++) {
          expect(await a.increment("e-0", 0, 1n, "later-" + i)).toBe(BigInt(i + 1));
        }
        const max = (1n << 63n) - 1n;
        expect(await a.increment("e-0", 9, max, "max")).toBe(max);
        await expect(b.increment("e-0", 9, 1n, "overflow")).rejects.toThrow(RangeError);
      } finally {
        await Promise.all([client.close(), peer.close()]);
      }
      const reopened = await connect();
      try {
        const counters = new KeyedCounters(reopened, "visits", 10);
        expect(await counters.increment("e-0", 1, 2n, "a")).toBe(2n);
        expect((await counters.read("e-0"))[1]).toBe(8n);
      } finally {
        await reopened.close();
      }
    });
  }, 120_000);
});
