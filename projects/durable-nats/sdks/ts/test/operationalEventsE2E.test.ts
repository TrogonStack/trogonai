import { describe, expect, it, vi } from "vitest";
import type { Context } from "../src/context.js";
import { LocalNetwork } from "../src/network.js";
import type { WorkerOperationalEvent } from "../src/operationalEvents.js";
import { Worker } from "../src/worker.js";
import {
  createPendingWait,
  createReleasedTask,
  executeMessage,
  readPromise,
  settleWait,
  waitForOperationalEvent,
} from "./operationalEventsTestUtils.js";

describe("worker operational events end to end", () => {
  it("emits the exact sequence for a step, suspension, and resume", async () => {
    const network = new LocalNetwork();
    const group = "ops-e2e";
    const rootId = "ops-e2e-root";
    const waitId = "ops-e2e-approval";
    const events: WorkerOperationalEvent[] = [];
    const worker = Worker.createLocal(network, group, "pid", {
      operationalEvents: (event) => { events.push(event); },
    });

    const increment = (value: unknown) => Number(value) + 1;
    worker.register("workflow", function* (ctx: Context) {
      const stepped = yield* ctx.step(increment, 1);
      const approval = yield* ctx.external<string>(waitId);
      return `${stepped}:${approval}`;
    });

    await createPendingWait(network, waitId);
    await createReleasedTask(network, rootId, "workflow", group);
    await worker.start();
    await network.publish(`workers.${group}`, executeMessage(rootId, 1));

    await waitForOperationalEvent(
      events,
      (event) => event.name === "handler_finished" && event.outcome === "suspended",
    );
    await new Promise((resolve) => setTimeout(resolve, 30));
    await settleWait(network, waitId, "approved");

    await vi.waitFor(async () => {
      expect((await readPromise(network, rootId)).state).toBe("resolved");
    });
    await waitForOperationalEvent(
      events,
      (event) => event.name === "handler_finished" && event.outcome === "completed",
    );
    await worker.stop();

    expect(events).toEqual([
      { name: "handler_admitted", unit: "count" },
      { name: "handler_finished", unit: "count", outcome: "suspended" },
      { name: "handler_admitted", unit: "count" },
      {
        name: "wait_latency",
        unit: "ms",
        waitMs: expect.any(Number),
        resume: "redelivery",
      },
      {
        name: "replay_performed",
        unit: "count",
        recordedSteps: 1,
        matched: true,
      },
      { name: "handler_finished", unit: "count", outcome: "completed" },
    ]);
    const wait = events.find((event) => event.name === "wait_latency");
    if (wait?.name !== "wait_latency") throw new Error("missing wait latency event");
    expect(Number.isInteger(wait.waitMs)).toBe(true);
    expect(wait.waitMs).toBeGreaterThanOrEqual(20);
  });
});
