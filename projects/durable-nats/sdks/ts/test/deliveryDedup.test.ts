/**
 * deliveryDedup.test.ts
 *
 * A task message delivered twice must not acquire or run the task twice,
 * while a later attempt (higher version) of the same task still runs.
 *
 * Uses LocalNetwork, no Docker required.
 */

import { describe, it, expect } from "vitest";
import { LocalNetwork } from "../src/network.js";
import { Worker } from "../src/worker.js";
import { defaultCodec } from "../src/codec.js";
import { Constant } from "../src/retry.js";
import type { RequestEnvelope } from "../src/wire.js";

const te = new TextEncoder();
const GROUP = "dedup";

function executeMsg(taskId: string, version: number): Uint8Array {
  return te.encode(
    JSON.stringify({
      kind: "execute",
      head: { serverUrl: "" },
      data: { task: { id: taskId, version } },
    }),
  );
}

class CountingNetwork extends LocalNetwork {
  acquires = 0;

  override async send<TReq, TRes>(env: RequestEnvelope<TReq>) {
    if (env.kind === "task.acquire") this.acquires++;
    return super.send<TReq, TRes>(env);
  }
}

async function setupTask(network: LocalNetwork, taskId: string, fnName: string): Promise<void> {
  const create = {
    kind: "promise.create",
    head: { corrId: "", version: "" },
    data: {
      id: taskId,
      timeoutAt: Date.now() + 60_000,
      param: defaultCodec.encode([]),
      tags: { "workflow:fn": fnName, "workflow:target": `workers.${GROUP}` },
    },
  };
  const resp = await network.send<unknown, { task: { version: number } }>({
    kind: "task.create",
    head: { corrId: "", version: "" },
    data: { pid: "pid", ttl: 30_000, action: create },
  });
  await network.send({
    kind: "task.release",
    head: { corrId: "", version: "" },
    data: { id: taskId, version: resp.data.task.version },
  });
}

function deferred(): { promise: Promise<void>; resolve: () => void } {
  let resolve!: () => void;
  const promise = new Promise<void>((r) => (resolve = r));
  return { promise, resolve };
}

describe("duplicate task delivery", () => {
  it("runs and acquires once when the same message arrives twice concurrently", async () => {
    const network = new CountingNetwork();
    const worker = Worker.createLocal(network, GROUP, "pid");
    const started = deferred();
    const release = deferred();
    let runs = 0;
    worker.register("slow", async () => {
      runs++;
      started.resolve();
      await release.promise;
      return "done";
    });
    await worker.start();
    await setupTask(network, "dup-1", "slow");

    network.publish(`workers.${GROUP}`, executeMsg("dup-1", 1));
    await started.promise;
    network.publish(`workers.${GROUP}`, executeMsg("dup-1", 1));
    await new Promise((r) => setTimeout(r, 20));
    release.resolve();
    await new Promise((r) => setTimeout(r, 50));

    expect(runs).toBe(1);
    expect(network.acquires).toBe(1);
    await worker.stop();
  });

  it("still runs a higher-version redelivery after the first attempt finished", async () => {
    const network = new CountingNetwork();
    const worker = Worker.createLocal(network, GROUP, "pid");
    let runs = 0;
    worker.register(
      "flaky",
      async () => {
        runs++;
        if (runs === 1) throw new Error("first attempt fails");
        return "done";
      },
      { retry: new Constant({ maxAttempts: 3, delayMs: 0 }) },
    );
    await worker.start();
    await setupTask(network, "dup-2", "flaky");

    network.publish(`workers.${GROUP}`, executeMsg("dup-2", 1));
    await new Promise((r) => setTimeout(r, 100));

    expect(runs).toBe(2);
    expect(network.acquires).toBe(2);
    await worker.stop();
  });
});
