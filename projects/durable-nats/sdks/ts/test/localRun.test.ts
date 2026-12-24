import { expect, it } from "vitest";
import { Client } from "../src/index.ts";
import { NoOpTraceCollector } from "../src/trace.ts";

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((complete) => { resolve = complete; });
  return { promise, resolve };
}

it("returns the retained local result without repeating the handler", async () => {
  const client = Client.local();
  const calls: unknown[] = [];
  client.register("effect", async (_ctx, value) => {
    calls.push(value);
    return value;
  });

  try {
    const original = await client.run("retained", "effect", ["original"]);
    await expect(original.result()).resolves.toBe("original");

    const repeated = await client.run("retained", "effect", ["duplicate"]);
    await expect(repeated.result()).resolves.toBe("original");

    const later = await client.run("later", "effect", ["later"]);
    await expect(later.result()).resolves.toBe("later");
    expect(calls).toEqual(["original", "later"]);
  } finally {
    await client.close();
  }
});

it("shares an active local run with callers using the same promise ID", async () => {
  const client = Client.local();
  const entered = deferred<void>();
  const release = deferred<void>();
  const calls: unknown[] = [];
  client.register("effect", async (_ctx, value) => {
    calls.push(value);
    if (value !== "later") {
      entered.resolve();
      await release.promise;
    }
    return value;
  });

  try {
    const original = await client.run("active", "effect", ["original"]);
    await entered.promise;
    expect((await client.promises.get("active")).state).toBe("pending");

    const repeated = await client.run("active", "effect", ["duplicate"]);
    const later = await client.run("later", "effect", ["later"]);
    await expect(later.result()).resolves.toBe("later");
    expect((await client.promises.get("active")).state).toBe("pending");

    release.resolve();
    await expect(Promise.all([original.result(), repeated.result()])).resolves.toEqual(["original", "original"]);
    expect(calls).toEqual(["original", "later"]);
  } finally {
    release.resolve();
    await client.close();
  }
});

it("lets a later local start resume a workflow after it suspended", async () => {
  const suspended = deferred<string[]>();
  const trace = new class extends NoOpTraceCollector {
    override suspend(id: string, awaitedIds: string[]): void {
      if (id === "waiting") suspended.resolve(awaitedIds);
    }
  }();
  const client = Client.local({ trace });
  client.register("workflow", function* (ctx) {
    return yield* ctx.rpc<string>("confirm");
  });

  try {
    const initial = await client.run("waiting", "workflow");
    await expect(suspended.promise).resolves.toEqual(["waiting.0"]);
    expect((await client.promises.get("waiting")).state).toBe("pending");
    await client.promises.resolve("waiting.0", "confirmed");

    const resumed = await client.run("waiting", "workflow");
    await expect(Promise.all([initial.result(), resumed.result()])).resolves.toEqual(["confirmed", "confirmed"]);
  } finally {
    await client.close();
  }
});
