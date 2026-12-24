/**
 * localBackendStateMachine.test.ts
 *
 * Verifies LocalNetwork state machine correctness against the Rust engine's
 * behavior (promises.rs, tasks.rs, schedules.rs).
 *
 * Tests cover:
 *  1. promise.register_callback on an already-settled awaited promise re-dispatches
 *     a suspended awaiter task (promises.rs:408-416).
 *  2. task.suspend callback dedup prevents duplicate resumes (tasks.rs:450-455).
 *  3. task.fulfill returns 409 (not 404) when the settle target promise is
 *     missing, mirroring the server's promise_ok conflict check (tasks.rs).
 *  4. Settling an already-settled promise is a no-op (no duplicate side effects).
 *
 * No Docker or NATS required.
 */

import { describe, it, expect } from "vitest";
import { LocalNetwork } from "../src/network.js";
import type {
  RequestEnvelope,
  PromiseCreateData,
  PromiseSettleData,
  TaskCreateData,
  TaskSuspendData,
  TaskFulfillData,
  ScheduleCreateData,
} from "../src/wire.js";
import { VERSION } from "../src/wire.js";

const GROUP = "test";
const TARGET = `workers.${GROUP}`;

function makePid(): string {
  return `pid-${Math.random().toString(36).slice(2)}`;
}

/**
 * Creates a promise AND a task in acquired state via task.create.
 * Returns the acquired task version (always 1 for a fresh task).
 */
async function createAcquiredTask(
  network: LocalNetwork,
  id: string,
  pid: string,
): Promise<number> {
  const req: RequestEnvelope<TaskCreateData> = {
    kind: "task.create",
    head: { corrId: "", version: "" },
    data: {
      pid,
      ttl: 30_000,
      action: {
        kind: "promise.create",
        head: { corrId: "", version: "" },
        data: {
          id,
          timeoutAt: Date.now() + 60_000,
          tags: { "workflow:target": TARGET },
        },
      },
    },
  };
  const resp = await network.send<TaskCreateData, { task: { version: number } }>(req);
  return resp.data.task.version;
}

/** Creates a plain promise with no workflow:target (not dispatchable). */
async function createPlainPromise(network: LocalNetwork, id: string): Promise<void> {
  const req: RequestEnvelope<PromiseCreateData> = {
    kind: "promise.create",
    head: { corrId: "", version: "" },
    data: { id, timeoutAt: Date.now() + 60_000 },
  };
  await network.send(req);
}

/**
 * Creates a promise tagged workflow:external == "true" (no workflow:target),
 * i.e. external per is_external but not dispatchable. Used as an awaited
 * promise for promise.register_callback, which now rejects non-external
 * awaited promises with 422 "awaited promise is not external".
 */
async function createExternalPromise(network: LocalNetwork, id: string): Promise<void> {
  const req: RequestEnvelope<PromiseCreateData> = {
    kind: "promise.create",
    head: { corrId: "", version: "" },
    data: { id, timeoutAt: Date.now() + 60_000, tags: { "workflow:external": "true" } },
  };
  await network.send(req);
}

async function settlePromise(
  network: LocalNetwork,
  id: string,
  state: "resolved" | "rejected" = "resolved",
): Promise<void> {
  const req: RequestEnvelope<PromiseSettleData> = {
    kind: "promise.settle",
    head: { corrId: "", version: "" },
    data: { id, state, value: {} },
  };
  await network.send(req);
}

async function suspendTask(
  network: LocalNetwork,
  taskId: string,
  version: number,
  awaitedIds: string[],
): Promise<{ shouldResume: boolean }> {
  const actions = awaitedIds.map((awaitedId) => ({
    kind: "promise.register_callback",
    head: { corrId: "", version: VERSION },
    data: { awaiter: taskId, awaited: awaitedId },
  }));
  const resp = await network.send<TaskSuspendData, unknown>({
    kind: "task.suspend",
    head: { corrId: "", version: "" },
    data: { id: taskId, version, actions },
  });
  return { shouldResume: (resp as { head: { status: number } }).head.status === 300 };
}

function tasksMap(
  network: LocalNetwork,
): Map<string, { state: string; resumes: string[]; version: number }> {
  return (network as unknown as { tasks: Map<string, { state: string; resumes: string[]; version: number }> }).tasks;
}

function promisesMap(
  network: LocalNetwork,
): Map<string, { settledAt: number | undefined; state: string }> {
  return (network as unknown as { promises: Map<string, { settledAt: number | undefined; state: string }> }).promises;
}

describe("LocalNetwork state machine", () => {
  describe("promise.register_listener requires an external awaited promise", () => {
    it("returns 422 when the awaited promise is pending and not external", async () => {
      const network = new LocalNetwork();

      await createPlainPromise(network, "listener-not-external-1");

      await expect(
        network.send({
          kind: "promise.register_listener",
          head: { corrId: "", version: "" },
          data: { awaited: "listener-not-external-1", address: "_INBOX.test.not-external" },
        }),
      ).rejects.toMatchObject({
        message: expect.stringContaining("awaited promise is not external"),
        status: 422,
      });
    });

    it("registers the listener and returns 200 when the awaited promise is pending and external", async () => {
      const network = new LocalNetwork();
      const inbox = "_INBOX.test.external-listener";
      let unblockCount = 0;

      await network.subscribe(inbox, () => {
        unblockCount++;
      });

      await createExternalPromise(network, "listener-external-1");

      const resp = await network.send<
        { awaited: string; address: string },
        { promise: { state: string } }
      >({
        kind: "promise.register_listener",
        head: { corrId: "", version: "" },
        data: { awaited: "listener-external-1", address: inbox },
      });
      expect(resp.head.status).toBe(200);
      expect(resp.data.promise.state).toBe("pending");

      await settlePromise(network, "listener-external-1");
      expect(unblockCount).toBe(1);
    });
  });

  describe("promise.register_callback on already-settled awaited", () => {
    it("adds a resume entry when awaited is already settled and awaiter task is acquired", async () => {
      const network = new LocalNetwork();
      const pid = makePid();

      await createAcquiredTask(network, "awaiter-1", pid);
      await createExternalPromise(network, "awaited-1");

      await settlePromise(network, "awaited-1");

      await network.send({
        kind: "promise.register_callback",
        head: { corrId: "", version: "" },
        data: { awaiter: "awaiter-1", awaited: "awaited-1" },
      });

      const t = tasksMap(network).get("awaiter-1")!;
      expect(t.resumes).toContain("awaited-1");
    });

    it("transitions a suspended awaiter task to pending and re-dispatches when awaited is already settled", async () => {
      const network = new LocalNetwork();
      const pid = makePid();
      const executedVersions: number[] = [];

      await network.subscribe(TARGET, (raw) => {
        const msg = JSON.parse(new TextDecoder().decode(raw)) as {
          kind: string;
          data: { task: { version: number } };
        };
        if (msg.kind === "execute") {
          executedVersions.push(msg.data.task.version);
        }
      });

      const version = await createAcquiredTask(network, "awaiter-2", pid);
      await createExternalPromise(network, "awaited-2");

      await settlePromise(network, "awaited-2");

      // Force the task into suspended state to model the race: awaited settled
      // before the callback registration reached the engine.
      const t = tasksMap(network).get("awaiter-2")!;
      t.state = "suspended";
      t.resumes = [];
      executedVersions.length = 0;

      await network.send({
        kind: "promise.register_callback",
        head: { corrId: "", version: "" },
        data: { awaiter: "awaiter-2", awaited: "awaited-2" },
      });

      expect(t.state).toBe("pending");
      expect(t.resumes).toContain("awaited-2");
      expect(executedVersions.length).toBeGreaterThan(0);
      void version;
    });
  });

  describe("task.suspend callback dedup", () => {
    it("does not produce duplicate resumes when the same (awaiter, awaited) pair is registered twice", async () => {
      const network = new LocalNetwork();
      const pid = makePid();

      const version = await createAcquiredTask(network, "awaiter-3", pid);
      await createExternalPromise(network, "awaited-3");

      // First suspend.
      const r1 = await suspendTask(network, "awaiter-3", version, ["awaited-3"]);
      expect(r1.shouldResume).toBe(false);

      // Force back to acquired to simulate redelivery.
      const t = tasksMap(network).get("awaiter-3")!;
      t.state = "acquired";

      // Second suspend with the same awaited.
      const r2 = await suspendTask(network, "awaiter-3", version, ["awaited-3"]);
      expect(r2.shouldResume).toBe(false);

      t.state = "suspended";

      // Settle the awaited promise; the awaiter must get exactly one resume entry.
      await settlePromise(network, "awaited-3");

      const resumesForAwaited = t.resumes.filter((id) => id === "awaited-3");
      expect(resumesForAwaited).toHaveLength(1);
    });
  });

  describe("task.fulfill validates promise existence before mutating task", () => {
    it("returns 409 and leaves task in acquired state when the settle target does not exist", async () => {
      const network = new LocalNetwork();
      const pid = makePid();

      const version = await createAcquiredTask(network, "fulfill-task-1", pid);

      const t = tasksMap(network).get("fulfill-task-1")!;
      expect(t.state).toBe("acquired");

      const fulfillReq: RequestEnvelope<TaskFulfillData> = {
        kind: "task.fulfill",
        head: { corrId: "", version: "" },
        data: {
          id: "fulfill-task-1",
          version,
          action: {
            kind: "promise.settle",
            head: { corrId: "", version: "" },
            data: { id: "nonexistent-promise", state: "resolved", value: {} },
          },
        },
      };

      await expect(network.send(fulfillReq)).rejects.toMatchObject({
        message: expect.stringContaining("409"),
      });

      expect(tasksMap(network).get("fulfill-task-1")!.state).toBe("acquired");
    });

    it("returns 409 when the task's own backing promise is missing", async () => {
      const network = new LocalNetwork();
      const pid = makePid();

      const version = await createAcquiredTask(network, "fulfill-task-no-own-promise", pid);
      promisesMap(network).delete("fulfill-task-no-own-promise");

      const fulfillReq: RequestEnvelope<TaskFulfillData> = {
        kind: "task.fulfill",
        head: { corrId: "", version: "" },
        data: {
          id: "fulfill-task-no-own-promise",
          version,
          action: {
            kind: "promise.settle",
            head: { corrId: "", version: "" },
            data: { id: "fulfill-task-no-own-promise", state: "resolved", value: {} },
          },
        },
      };

      await expect(network.send(fulfillReq)).rejects.toMatchObject({
        message: expect.stringContaining("409"),
      });

      expect(tasksMap(network).get("fulfill-task-no-own-promise")!.state).toBe("acquired");
    });

    it("fulfills successfully when the settle target promise exists", async () => {
      const network = new LocalNetwork();
      const pid = makePid();

      const version = await createAcquiredTask(network, "fulfill-task-2", pid);

      const fulfillReq: RequestEnvelope<TaskFulfillData> = {
        kind: "task.fulfill",
        head: { corrId: "", version: "" },
        data: {
          id: "fulfill-task-2",
          version,
          action: {
            kind: "promise.settle",
            head: { corrId: "", version: "" },
            data: { id: "fulfill-task-2", state: "resolved", value: {} },
          },
        },
      };

      const resp = await network.send<TaskFulfillData, { promise: { state: string } }>(fulfillReq);
      expect(resp.data.promise.state).toBe("resolved");
      expect(tasksMap(network).get("fulfill-task-2")!.state).toBe("fulfilled");
    });
  });

  describe("settling an already-settled promise is a no-op", () => {
    it("does not fire duplicate unblock messages on re-settle", async () => {
      const network = new LocalNetwork();
      const inbox = "_INBOX.test.noop-unblock";
      let unblockCount = 0;

      await network.subscribe(inbox, () => {
        unblockCount++;
      });

      await createExternalPromise(network, "noop-settle-1");

      await network.send({
        kind: "promise.register_listener",
        head: { corrId: "", version: "" },
        data: { awaited: "noop-settle-1", address: inbox },
      });

      await settlePromise(network, "noop-settle-1");
      expect(unblockCount).toBe(1);

      await settlePromise(network, "noop-settle-1");
      expect(unblockCount).toBe(1);

      const sp = promisesMap(network).get("noop-settle-1")!;
      expect(sp.settledAt).toBeDefined();
    });

    it("does not dispatch duplicate execute messages to worker on re-settle of a depended-on promise", async () => {
      const network = new LocalNetwork();
      const pid = makePid();
      const executeVersions: number[] = [];

      await network.subscribe(TARGET, (raw) => {
        const msg = JSON.parse(new TextDecoder().decode(raw)) as {
          kind: string;
          data: { task: { version: number } };
        };
        if (msg.kind === "execute") {
          executeVersions.push(msg.data.task.version);
        }
      });

      const version = await createAcquiredTask(network, "awaiter-noop", pid);
      await createExternalPromise(network, "dep-settle");

      await suspendTask(network, "awaiter-noop", version, ["dep-settle"]);
      executeVersions.length = 0;

      await settlePromise(network, "dep-settle");
      const afterFirst = executeVersions.length;
      expect(afterFirst).toBe(1);

      await settlePromise(network, "dep-settle");
      expect(executeVersions.length).toBe(afterFirst);
    });
  });

  describe("settling a promise fulfills its same-id task", () => {
    it("fulfills an acquired task with no workflow:target tag when its own promise settles", async () => {
      // task.create now requires a non-empty workflow:target tag on the
      // nested action (400 "bad request" otherwise), so a targetless task
      // cannot be created via task.create. Seed the promise and its acquired
      // task directly to exercise settlePromise's same-id fulfillment, which
      // is independent of the workflow:target tag (network.ts settlePromise).
      const network = new LocalNetwork();

      await createPlainPromise(network, "notarget-fulfill");

      tasksMap(network).set("notarget-fulfill", {
        state: "acquired",
        resumes: [],
        version: 1,
      });

      expect(tasksMap(network).get("notarget-fulfill")!.state).toBe("acquired");

      await settlePromise(network, "notarget-fulfill");

      const t = tasksMap(network).get("notarget-fulfill")!;
      expect(t.state).toBe("fulfilled");
    });
  });

  describe("a timer can never be targeted (tags_timer_targeted)", () => {
    it("rejects promise.create with workflow:timer and a non-empty workflow:target", async () => {
      const network = new LocalNetwork();

      await expect(
        network.send<PromiseCreateData, unknown>({
          kind: "promise.create",
          head: { corrId: "", version: "" },
          data: {
            id: "timer-targeted-promise",
            timeoutAt: Date.now() + 60_000,
            tags: { "workflow:timer": "true", "workflow:target": TARGET },
          },
        }),
      ).rejects.toMatchObject({ status: 400 });

      expect(promisesMap(network).has("timer-targeted-promise")).toBe(false);
    });

    it("allows promise.create with workflow:timer and an empty workflow:target", async () => {
      const network = new LocalNetwork();

      const resp = await network.send<PromiseCreateData, unknown>({
        kind: "promise.create",
        head: { corrId: "", version: "" },
        data: {
          id: "timer-empty-target-promise",
          timeoutAt: Date.now() + 60_000,
          tags: { "workflow:timer": "true", "workflow:target": "" },
        },
      });

      expect((resp as { head: { status: number } }).head.status).toBe(200);
    });

    it("rejects task.create whose nested promise.create action is timer-targeted", async () => {
      const network = new LocalNetwork();

      const req: RequestEnvelope<TaskCreateData> = {
        kind: "task.create",
        head: { corrId: "", version: "" },
        data: {
          pid: makePid(),
          ttl: 30_000,
          action: {
            kind: "promise.create",
            head: { corrId: "", version: "" },
            data: {
              id: "timer-targeted-task",
              timeoutAt: Date.now() + 60_000,
              tags: { "workflow:timer": "true", "workflow:target": TARGET },
            },
          },
        },
      };

      await expect(network.send(req)).rejects.toMatchObject({ status: 400 });
    });

    it("rejects schedule.create whose promiseTags are timer-targeted", async () => {
      const network = new LocalNetwork();

      await expect(
        network.send<ScheduleCreateData, unknown>({
          kind: "schedule.create",
          head: { corrId: "", version: "" },
          data: {
            id: "timer-targeted-schedule",
            cron: "0 0 * * *",
            promiseId: "timer-targeted-schedule-{ts}",
            promiseTimeout: Date.now() + 60_000,
            promiseTags: { "workflow:timer": "true", "workflow:target": TARGET },
          },
        }),
      ).rejects.toMatchObject({ status: 400 });

      await expect(
        network.send({
          kind: "schedule.get",
          head: { corrId: "", version: "" },
          data: { id: "timer-targeted-schedule" },
        }),
      ).rejects.toMatchObject({ status: 404 });
    });
  });

  describe("workflow:scope == 'global' counts as external", () => {
    it("accepts promise.register_listener for a pending promise tagged workflow:scope=global", async () => {
      const network = new LocalNetwork();

      await network.send<PromiseCreateData, unknown>({
        kind: "promise.create",
        head: { corrId: "", version: "" },
        data: {
          id: "global-scope-awaited",
          timeoutAt: Date.now() + 60_000,
          tags: { "workflow:scope": "global" },
        },
      });

      const resp = await network.send({
        kind: "promise.register_listener",
        head: { corrId: "", version: "" },
        data: { awaited: "global-scope-awaited", address: "_INBOX.test.global-scope" },
      });

      expect((resp as { head: { status: number } }).head.status).toBe(200);
    });

    it("still rejects promise.register_listener when workflow:scope is not 'global'", async () => {
      const network = new LocalNetwork();

      await createPlainPromise(network, "local-scope-awaited");

      await expect(
        network.send({
          kind: "promise.register_listener",
          head: { corrId: "", version: "" },
          data: { awaited: "local-scope-awaited", address: "_INBOX.test.local-scope" },
        }),
      ).rejects.toMatchObject({ status: 422 });
    });
  });
});
