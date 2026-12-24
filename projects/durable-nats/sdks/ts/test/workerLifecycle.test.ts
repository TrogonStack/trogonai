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

async function createReleasedTask(network: LocalNetwork, id: string, functionName: string): Promise<void> {
  const action = {
    kind: "promise.create",
    head: { corrId: "", version: "" },
    data: {
      id,
      timeoutAt: Date.now() + 60_000,
      param: defaultCodec.encode([]),
      tags: { "workflow:fn": functionName, "workflow:target": "workers.lifecycle" },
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

describe("worker shutdown", () => {
  it("waits for an active handler before closing", async () => {
    const network = new LocalNetwork();
    const worker = Worker.createLocal(network, "lifecycle", "pid");
    const entered = deferred<void>();
    const release = deferred<void>();

    worker.register("slow", async () => {
      entered.resolve();
      await release.promise;
      return "done";
    });
    await worker.start();
    await createReleasedTask(network, "shutdown-1", "slow");
    network.publish("workers.lifecycle", executeMessage("shutdown-1", 1));
    await entered.promise;

    const stopping = worker.stop();
    const resolvedBeforeRelease = await Promise.race([
      stopping.then(() => true),
      new Promise<boolean>((resolve) => setTimeout(() => resolve(false), 20)),
    ]);

    expect(resolvedBeforeRelease).toBe(false);
    release.resolve();
    await stopping;
    await expect(network.send({
      kind: "promise.get",
      head: { corrId: "", version: "" },
      data: { id: "shutdown-1" },
    })).resolves.toMatchObject({ data: { promise: { state: "resolved" } } });
  });

  it("returns an unknown outcome when the drain deadline expires", async () => {
    const network = new LocalNetwork();
    const worker = Worker.createLocal(network, "lifecycle-deadline", "pid");
    const entered = deferred<void>();
    const release = deferred<void>();

    worker.register("slow", async () => {
      entered.resolve();
      await release.promise;
      return "done";
    });
    await worker.start();
    await createReleasedTask(network, "shutdown-deadline", "slow");
    network.publish("workers.lifecycle-deadline", executeMessage("shutdown-deadline", 1));
    await entered.promise;

    await expect(worker.stop({ timeoutMs: 5 })).resolves.toMatchObject({
      outcome: "deadline",
      unknownOutcome: true,
      activeDeliveries: 1,
    });
    release.resolve();
  });

  it("counts running handlers without admission waiters at the drain deadline", async () => {
    const network = new LocalNetwork();
    const worker = Worker.createLocal(network, "lifecycle-admission-deadline", "pid", { maxConcurrency: 1 });
    const entered = deferred<void>();
    const release = deferred<void>();
    let started = 0;

    worker.register("slow", async () => {
      started++;
      entered.resolve();
      await release.promise;
      return "done";
    });
    await worker.start();
    for (const id of ["admission-deadline-1", "admission-deadline-2"]) {
      await createReleasedTask(network, id, "slow");
      network.publish("workers.lifecycle-admission-deadline", executeMessage(id, 1));
    }
    await entered.promise;
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(started).toBe(1);

    await expect(worker.stop({ timeoutMs: 5 })).resolves.toMatchObject({
      outcome: "deadline",
      unknownOutcome: true,
      activeDeliveries: 1,
    });
    release.resolve();
  });

  it("rejects an invalid drain deadline", async () => {
    const worker = Worker.createLocal(new LocalNetwork(), "lifecycle-invalid", "pid");
    await expect(worker.stop({ timeoutMs: Number.NaN })).rejects.toThrow("finite non-negative");
  });
});
