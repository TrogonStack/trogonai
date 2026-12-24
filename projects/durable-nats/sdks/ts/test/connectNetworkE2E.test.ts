/**
 * connectNetworkE2E.test.ts
 *
 * End-to-end test for ConnectNetwork HTTP transport.
 *
 * Enable with: DURABLE_NATS_E2E=1 pnpm test test/connectNetworkE2E.test.ts
 *
 * Requirements:
 *   - Docker available.
 *   - ../../../target/debug/durable-nats binary.
 */

import { describe, it, expect } from "vitest";
import { sleep } from "./helpers/e2e.js";
import { withLiveEngine } from "./helpers/liveHarness.ts";

const E2E = process.env["DURABLE_NATS_E2E"] === "1";

async function awaitSettled(
  client: { promises: { get(id: string): Promise<{ state: string; value: unknown }> } },
  id: string,
  codec: { decode(v: unknown): unknown },
  maxAttempts = 120,
): Promise<unknown> {
  for (let i = 0; i < maxAttempts; i++) {
    await sleep(500);
    const p = await client.promises.get(id);
    if (p.state === "resolved") return codec.decode(p.value);
    if (p.state !== "pending") throw new Error(`promise ${id} settled as "${p.state}"`);
  }
  throw new Error(`promise ${id} did not settle after ${maxAttempts} polls`);
}

describe.skipIf(!E2E)("ConnectNetwork HTTP transport e2e", () => {
  it(
    "workflow registered with ConnectNetwork httpUrl resolves correctly",
    async (context) => {
      await withLiveEngine(context, async (engine) => {
        const { Client } = await import("../src/client.js");
        const { Worker } = await import("../src/worker.js");
        const { defaultCodec } = await import("../src/codec.js");

        const group = "connect-e2e-workers";
        const origin = "connect-e2e-client";

        const client = await Client.connect({
          natsUrl: engine.natsUrl,
          httpUrl: engine.httpUrl,
          group,
          origin,
        });
        const worker = await Worker.connect({
          url: engine.natsUrl,
          group,
          pid: "connect-e2e-pid",
          ttl: 30_000,
          origin,
        });

        try {
          worker.register("double", async (_ctx: unknown, n: unknown) => (n as number) * 2);
          await worker.start();

          const wfId = `connect-e2e-wf-${Date.now()}`;
          const handle = await client.run(wfId, "double", [21], {
            timeoutAt: Date.now() + 60_000,
          });

          const result = await awaitSettled(client, handle.id, defaultCodec);
          expect(result).toBe(42);
        } finally {
          await worker.stop();
          await client.close();
        }
      });
    },
    120_000,
  );
});

describe.skipIf(!E2E)("ConnectNetwork lazy NATS e2e", () => {
  it(
    "Client.connect does not dial NATS eagerly and succeeds with bogus natsUrl",
    async (context) => {
      await withLiveEngine(context, async (engine) => {
        const { Client } = await import("../src/client.js");

        const group = "lazy-nats-e2e-workers";
        const origin = "lazy-nats-e2e-client";
        const bogusNatsUrl = "nats://127.0.0.1:1";

        const client = await Client.connect({
          natsUrl: bogusNatsUrl,
          httpUrl: engine.httpUrl,
          group,
          origin,
        });

        try {
          const wfId = `lazy-nats-create-${Date.now()}`;
          const handle = await client.promises.create(wfId, { timeoutAt: Date.now() + 60_000 });
          expect(handle.id).toBe(wfId);

          const p = await client.promises.get(wfId);
          expect(p.state).toBe("pending");

          await client.promises.resolve(wfId, "done");

          const result = await handle.result();
          expect(result).toBe("done");
        } finally {
          await client.close();
        }
      });
    },
    120_000,
  );

  it(
    "result() completes via polling when NATS is unreachable without a subscribe failure error",
    async (context) => {
      await withLiveEngine(context, async (engine) => {
        const { Client } = await import("../src/client.js");

        const group = "lazy-poll-workers";
        const origin = "lazy-poll-client";
        const bogusNatsUrl = "nats://127.0.0.1:1";

        const client = await Client.connect({
          natsUrl: bogusNatsUrl,
          httpUrl: engine.httpUrl,
          group,
          origin,
        });

        try {
          const wfId = `lazy-poll-wf-${Date.now()}`;
          const handle = await client.promises.create(wfId, { timeoutAt: Date.now() + 60_000 });

          setTimeout(() => {
            void client.promises.resolve(wfId, "settled");
          }, 1000);

          const result = await handle.result();
          expect(result).toBe("settled");
        } finally {
          await client.close();
        }
      });
    },
    120_000,
  );

  it(
    "Worker.start rejects with NATS error when natsUrl is unreachable",
    async () => {
      const { Worker } = await import("../src/worker.js");

      const bogusNatsUrl = "nats://127.0.0.1:1";
      const worker = await Worker.connect({
        url: bogusNatsUrl,
        group: "lazy-nats-worker",
        pid: "lazy-pid",
        ttl: 5_000,
      });

      let caught: unknown;
      try {
        await worker.start();
      } catch (err) {
        caught = err;
      }

      expect(caught).toBeInstanceOf(Error);
      expect((caught as Error).message.toLowerCase()).toMatch(/nats/);

      try {
        await worker.stop();
      } catch {
        // ignore
      }
    },
    30_000,
  );
});
