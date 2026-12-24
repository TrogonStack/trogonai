import { describe, expect, it } from "vitest";
import { defaultCodec } from "../src/codec.js";
import { LocalNetwork } from "../src/network.js";
import { Worker } from "../src/worker.js";

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((complete) => {
    resolve = complete;
  });
  return { promise, resolve };
}

function executeMessage(id: string, version: number): Uint8Array {
  return new TextEncoder().encode(JSON.stringify({
    kind: "execute",
    head: { serverUrl: "" },
    data: { task: { id, version } },
  }));
}

async function createReleasedTask(network: LocalNetwork, id: string, functionName = "slow"): Promise<void> {
  const action = {
    kind: "promise.create",
    head: { corrId: "", version: "" },
    data: {
      id,
      timeoutAt: Date.now() + 60_000,
      param: defaultCodec.encode([]),
      tags: { "workflow:fn": functionName, "workflow:target": "workers.admission" },
    },
  };
  const response = await network.send<unknown, { task: { version: number } }>({
    kind: "task.create",
    head: { corrId: "", version: "" },
    data: { pid: "pid", ttl: 30_000, action },
  });
  await network.send({
    kind: "task.release",
    head: { corrId: "", version: "" },
    data: { id, version: response.data.task.version },
  });
}

describe("worker admission", () => {
  it("rejects a task when this worker lacks the local handler", async () => {
    const network = new LocalNetwork();
    const worker = Worker.createLocal(network, "admission-missing", "pid");
    worker.register("other", async () => "ok");
    await worker.start();
    await createReleasedTask(network, "missing-handler", "notRegistered");
    network.publish("workers.admission-missing", executeMessage("missing-handler", 1));

    await expect.poll(async () => {
      const response = await network.send<{ id: string }, { promise: { state: string } }>({
        kind: "promise.get",
        head: { corrId: "", version: "" },
        data: { id: "missing-handler" },
      });
      return response.data.promise.state;
    }).toBe("rejected");
    await worker.stop();
  });

  it("limits active handlers while queued deliveries remain recoverable", async () => {
    const network = new LocalNetwork();
    const worker = Worker.createLocal(network, "admission", "pid", { maxConcurrency: 1 });
    const entered = [deferred<void>(), deferred<void>(), deferred<void>()];
    const release = [deferred<void>(), deferred<void>(), deferred<void>()];
    let active = 0;
    let maximum = 0;
    let started = 0;

    worker.register("slow", async () => {
      const index = started++;
      active++;
      maximum = Math.max(maximum, active);
      entered[index].resolve();
      await release[index].promise;
      active--;
      return index;
    });
    await worker.start();
    for (const id of ["admission-1", "admission-2", "admission-3"]) {
      await createReleasedTask(network, id);
      network.publish("workers.admission", executeMessage(id, 1));
    }

    await entered[0].promise;
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(maximum).toBe(1);
    expect(started).toBe(1);

    release[0].resolve();
    await entered[1].promise;
    release[1].resolve();
    await entered[2].promise;
    release[2].resolve();
    await worker.stop();

    for (const id of ["admission-1", "admission-2", "admission-3"]) {
      await expect(network.send({
        kind: "promise.get",
        head: { corrId: "", version: "" },
        data: { id },
      })).resolves.toMatchObject({ data: { promise: { state: "resolved" } } });
    }
  });
});
