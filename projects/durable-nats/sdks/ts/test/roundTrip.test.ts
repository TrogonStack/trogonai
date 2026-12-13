/**
 * End-to-end round-trip test.
 *
 * Skipped by default. Enable with:
 *   DURABLE_NATS_E2E=1 pnpm test
 *
 * Requirements:
 *   - Docker available (`docker run` directly).
 *   - `../../../target/debug/durable-nats` binary. Build with `cargo build`
 *     in the durable-execution directory.
 *
 * Pinned to `nats:2.14.6` for timer and cron message schedules. The server
 * enables scheduling when creating the workflow stream.
 */

import { describe, it, expect } from "vitest";
import { withLiveEngine } from "./helpers/liveHarness.ts";

const E2E = process.env["DURABLE_NATS_E2E"] === "1";

describe.skipIf(!E2E)("round-trip e2e", () => {
  it("creates, resolves, and reads back a promise end-to-end", async (context) => {
    await withLiveEngine(context, async (engine) => {
      const { Client } = await import("../src/client.js");

      const r = await Client.connect({
        natsUrl: engine.natsUrl,
        httpUrl: engine.httpUrl,
        group: "e2e-test",
        origin: "e2e-test",
      });

      try {
        const promiseId = `e2e-${Date.now()}`;

        const handle = await r.promises.create(promiseId, {
          timeoutAt: Date.now() + 60_000,
          param: { greeting: "hello" },
        });

        expect(handle.id).toBe(promiseId);

        const settled = await r.promises.resolve(promiseId, { answer: 42 });
        expect(settled.state).toBe("resolved");
        expect(settled.id).toBe(promiseId);

        const result = await handle.result();
        expect(result).toEqual({ answer: 42 });
      } finally {
        await r.close();
      }
    });
  }, 120_000);
});
