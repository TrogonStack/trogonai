import { afterEach, describe, expect, it } from "vitest";
import type { Context } from "../src/context.js";
import type { Effect } from "../src/coroutine.js";
import { FunctionRegistry } from "../src/registry.js";
import type { Worker } from "../src/worker.js";
import { attempt, setupTask, sleep, SpyNetwork, startWorker, getPromise } from "./helpers/replayHarness.js";

type Parent = (ctx: Context) => Generator<Effect, unknown, unknown>;

const CHILD_GROUP = "branches";

const CALLS: ReadonlyArray<{ name: string; parent: Parent }> = [
  {
    name: "rpc",
    parent: function* (ctx) {
      return yield* ctx.with({ group: CHILD_GROUP }).rpc("branch");
    },
  },
  {
    name: "beginRpc",
    parent: function* (ctx) {
      const branch = yield* ctx.with({ group: CHILD_GROUP }).beginRpc("branch");
      return yield* ctx.awaitFuture(branch);
    },
  },
  {
    name: "race",
    parent: function* (ctx) {
      return yield* ctx.race([ctx.with({ group: CHILD_GROUP }).rpc("branch")]);
    },
  },
  {
    name: "detached",
    parent: function* (ctx) {
      yield* ctx.with({ group: CHILD_GROUP }).detached("branch");
      return "done";
    },
  },
];

const workers: Worker[] = [];

afterEach(async () => {
  await Promise.all(workers.splice(0).map((worker) => worker.stop()));
});

async function remoteChildId(network: SpyNetwork): Promise<string> {
  const created = network.created.filter((id) => id !== "parent");
  for (const id of created) {
    if ((await getPromise(network, id))?.tags["workflow:fn"] === "branch") return id;
  }
  throw new Error(`no remote child among ${created.join(", ")}`);
}

describe("remote child handoff", () => {
  it.each(CALLS)("$name leaves the child's lease to the worker that will run it", async ({ parent }) => {
    const network = new SpyNetwork();
    const registry = new FunctionRegistry();
    registry.register("parent", parent as unknown as (...args: unknown[]) => unknown);

    await attempt(network, registry, "parent", "parent");

    const id = await remoteChildId(network);
    const acquired = await network.send<unknown, { task: { state: string; version: number } }>({
      kind: "task.acquire",
      head: { corrId: "", version: "" },
      data: { id, version: 0, pid: "branch-worker", ttl: 30_000 },
    });
    expect(acquired.data.task).toMatchObject({ state: "acquired", version: 1 });
    expect(network.kinds).not.toContain("task.create");
  });

  it.each(CALLS)("$name runs on the target worker without waiting for a lease to expire", async ({ parent }) => {
    const network = new SpyNetwork();
    let runs = 0;
    workers.push(await startWorker(network, CHILD_GROUP, (worker) => {
      worker.register("branch", async () => {
        runs += 1;
        return "ran";
      });
    }));
    workers.push(await startWorker(network, "parents", (worker) => {
      worker.register("parent", parent as unknown as (...args: unknown[]) => unknown);
    }));
    await setupTask(network, "parent", "parent", "starter", "parents");

    // Both workers hold 2 s leases, so finishing inside 1 s rules out a rescue.
    const deadline = Date.now() + 1_000;
    while (Date.now() < deadline) {
      if (runs > 0 && (await getPromise(network, "parent"))?.state === "resolved") break;
      await sleep(5);
    }
    expect((await getPromise(network, "parent"))?.state).toBe("resolved");
    expect(runs).toBe(1);
  });
});
