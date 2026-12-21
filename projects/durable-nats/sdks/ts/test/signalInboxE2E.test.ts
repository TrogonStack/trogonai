/**
 * signalInboxE2E.test.ts
 *
 * Live coverage for the durable signal inbox over the Connect transport.
 *
 * Enable with: DURABLE_NATS_E2E=1 DURABLE_NATS_E2E_BINARY=/absolute/path/to/durable-nats \
 *   pnpm vitest run test/signalInboxE2E.test.ts
 */

import { randomUUID } from "node:crypto";
import { describe, expect, it } from "vitest";
import { NatsNetwork, signalErrorCode } from "../src/index.js";
import { withLiveEngine } from "./helpers/liveHarness.ts";

const E2E = process.env["DURABLE_NATS_E2E"] === "1";

function errorStatus(error: unknown): number | undefined {
  return (error as { response?: { head?: { status?: number } } } | undefined)
    ?.response?.head?.status;
}

async function waitForTaskState(
  network: NatsNetwork,
  taskId: string,
  state: string,
  timeoutMs = 30_000,
): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const response = await network.send<
        { id: string },
        { task: { state: string } }
      >({
        kind: "task.get",
        head: { corrId: "", version: "" },
        data: { id: taskId },
      });
      if (response.data.task.state === state) return;
    } catch (error) {
      if (errorStatus(error) !== 404) throw error;
    }
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
  throw new Error(`task ${taskId} did not reach state ${state}`);
}

describe.skipIf(!E2E)("signal inbox e2e", () => {
  it(
    "sends, receipts, binds, receives, replays, dedupes and closes over Connect",
    async (context) => {
      await withLiveEngine(context, async (engine) => {
        const { Client } = await import("../src/client.js");
        const client = await Client.connect({
          natsUrl: engine.natsUrl,
          httpUrl: engine.httpUrl,
          group: "signal-e2e-workers",
          origin: `signal-e2e-client-${randomUUID()}`,
        });
        try {
          const inbox = `order-${randomUUID()}`;
          const identity = { inbox, signal: "approval", messageId: "m-1" };

          const sent = await client.signals.send({
            ...identity,
            payload: { decision: "approved" },
          });
          expect(sent.duplicate).toBe(false);
          expect(sent.receipt.sequence).toBe(1);
          expect(sent.receipt.state).toBe("accepted");
          expect(sent.activeGeneration).toBe(0);

          await expect(client.signals.send({
            ...identity,
            payload: { decision: "denied" },
          })).rejects.toMatchObject({
            response: {
              head: { status: 409 },
              data: {
                code: "conflict",
                receipt: { messageId: identity.messageId, sequence: sent.receipt.sequence },
              },
            },
          });

          const receipt = await client.signals.receipt(identity);
          expect(receipt.receipt.sequence).toBe(1);
          expect(receipt.receipt.state).toBe("accepted");
          expect(receipt.receipt.deliveryCount).toBe(0);

          const bound = await client.signals.bind({
            inbox,
            generation: 1,
            taskId: `task-${randomUUID()}`,
          });
          expect(bound).toEqual({
            inbox,
            activeGeneration: 1,
            taskId: bound.taskId,
          });

          const first = await client.signals.receive<{ decision: string }>({
            inbox,
            signal: "approval",
            generation: 1,
            cursor: 0,
          });
          expect(first.message?.payload).toEqual({ decision: "approved" });
          expect(first.message?.receipt.sequence).toBe(1);
          expect(first.message?.receipt.deliveryCount).toBe(1);
          expect(first.replay).toBe(false);
          expect(first.activeGeneration).toBe(1);

          const replay = await client.signals.receive<{ decision: string }>({
            inbox,
            signal: "approval",
            generation: 1,
            cursor: 0,
          });
          expect(replay.message?.payload).toEqual({ decision: "approved" });
          expect(replay.replay).toBe(true);
          expect(replay.message?.receipt.deliveryCount).toBe(1);

          const duplicate = await client.signals.send({
            ...identity,
            payload: { decision: "approved" },
          });
          expect(duplicate.duplicate).toBe(true);
          expect(duplicate.receipt.sequence).toBe(1);
          expect(duplicate.receipt.state).toBe("delivered");
          expect(duplicate.receipt.deliveryCount).toBe(1);

          const closed = await client.signals.close({ inbox });
          expect(closed).toEqual({ inbox, state: "terminal" });

          const compacted = await client.signals.receipt(identity);
          expect(compacted.receipt.sequence).toBe(1);
          expect(compacted.receipt.state).toBe("delivered");

          const afterClose = await client.signals.send({
            ...identity,
            payload: { decision: "approved" },
          });
          expect(afterClose.duplicate).toBe(true);
          expect(afterClose.receipt.sequence).toBe(1);
        } finally {
          await client.close();
        }
      });
    },
    120_000,
  );

  it(
    "refuses a send when the inbox capacity is full",
    async (context) => {
      await withLiveEngine(context, async (engine) => {
        const { Client } = await import("../src/client.js");
        const client = await Client.connect({
          natsUrl: engine.natsUrl,
          httpUrl: engine.httpUrl,
          group: "signal-e2e-capacity-workers",
          origin: `signal-e2e-capacity-${randomUUID()}`,
        });
        try {
          const inbox = `bounded-${randomUUID()}`;
          await client.signals.send({
            inbox,
            signal: "approval",
            messageId: "m-1",
            generation: 3,
            inboxCapacity: 1,
            signalCapacity: 1,
          });

          const error = await client.signals
            .send({ inbox, signal: "approval", messageId: "m-2" })
            .then(
              () => undefined,
              (caught: unknown) => caught,
            );

          expect(error).toBeInstanceOf(Error);
          expect(errorStatus(error)).toBe(429);
          expect(signalErrorCode(error)).toBe("inbox_full");
          expect(error).toMatchObject({
            response: { data: { retryable: true, activeGeneration: 3 } },
          });
        } finally {
          await client.close();
        }
      });
    },
    120_000,
  );

  it(
    "binds and receives from a running workflow context",
    async (context) => {
      await withLiveEngine(context, async (engine) => {
        const { Client } = await import("../src/client.js");
        const { Worker } = await import("../src/worker.js");
        const group = "signal-e2e-workflow-workers";
        const origin = `signal-e2e-workflow-${randomUUID()}`;
        const client = await Client.connect({
          natsUrl: engine.natsUrl,
          httpUrl: engine.httpUrl,
          group,
          origin,
        });
        const worker = await Worker.connect({
          url: engine.natsUrl,
          group,
          pid: `signal-e2e-pid-${randomUUID()}`,
          ttl: 30_000,
          origin,
        });
        try {
          const inbox = `workflow-${randomUUID()}`;
          await client.signals.send({
            inbox,
            signal: "approval",
            messageId: "m-1",
            payload: { decision: "approved" },
          });

          worker.register("signalWorkflow", function* (ctx) {
            const bound = yield* ctx.signalBind(inbox, 1);
            const delivery = yield* ctx.signalReceive<{ decision: string }>(
              inbox,
              "approval",
              { generation: 1, cursor: 0 },
            );
            return { bound, delivery };
          });
          await worker.start();

          const handle = await client.run(inbox, "signalWorkflow", [], {
            timeoutAt: Date.now() + 60_000,
          });
          const result = (await handle.result()) as {
            bound: { inbox: string; activeGeneration: number; taskId: string };
            delivery: {
              message: {
                payload: { decision: string };
                receipt: { deliveryCount: number };
              } | null;
            };
          };

          expect(result.bound.inbox).toBe(inbox);
          expect(result.bound.activeGeneration).toBe(1);
          expect(result.bound.taskId).toBe(inbox);
          expect(result.delivery.message?.payload).toEqual({ decision: "approved" });
          expect(result.delivery.message?.receipt.deliveryCount).toBe(1);
        } finally {
          await worker.stop();
          await client.close();
        }
      });
    },
    120_000,
  );

  it(
    "wakes a waiting workflow receive when a send arrives",
    async (context) => {
      await withLiveEngine(context, async (engine) => {
        const { Client } = await import("../src/client.js");
        const { Worker } = await import("../src/worker.js");
        const group = "signal-e2e-wait-workers";
        const origin = `signal-e2e-wait-${randomUUID()}`;
        const client = await Client.connect({
          natsUrl: engine.natsUrl,
          httpUrl: engine.httpUrl,
          group,
          origin,
        });
        const worker = await Worker.connect({
          url: engine.natsUrl,
          group,
          pid: `signal-e2e-wait-pid-${randomUUID()}`,
          ttl: 30_000,
          origin,
        });
        const nats = await NatsNetwork.connect({ url: engine.natsUrl }, origin);
        try {
          const inbox = `waiting-${randomUUID()}`;
          worker.register("waitingSignalWorkflow", function* (ctx) {
            yield* ctx.signalBind(inbox, 1);
            return yield* ctx.signalReceive<{ decision: string }>(
              inbox,
              "approval",
              { generation: 1, cursor: 0, wait: true },
            );
          });
          await worker.start();

          const handle = await client.run(inbox, "waitingSignalWorkflow", [], {
            timeoutAt: Date.now() + 60_000,
          });
          await waitForTaskState(nats, inbox, "suspended");

          await client.signals.send({
            inbox,
            signal: "approval",
            messageId: "m-1",
            payload: { decision: "approved" },
          });

          const result = (await handle.result()) as {
            message: {
              payload: { decision: string };
              receipt: { deliveryCount: number };
            } | null;
            waiting: boolean;
          };
          expect(result.message?.payload).toEqual({ decision: "approved" });
          expect(result.message?.receipt.deliveryCount).toBe(1);
          expect(result.waiting).toBe(false);
        } finally {
          await nats.close();
          await worker.stop();
          await client.close();
        }
      });
    },
    120_000,
  );
});
