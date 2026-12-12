import { describe, expect, it } from "vitest";
import { Client, type Context, type GeneratorFn } from "../src/index.ts";

async function leaf(): Promise<string> {
  return "done";
}

const nested: GeneratorFn<string> = function* nested(ctx: Context) {
  return yield* ctx.step<string>(leaf);
};

describe("local workflow deadlines", () => {
  it.each([false, true])("uses the recorded local root deadline, retained=%s", async (retained) => {
    const client = Client.local();
    try {
      const id = "local-root";
      const requestedDeadline = Date.now() + 60_000;
      const rootDeadline = retained ? requestedDeadline - 30_000 : requestedDeadline;
      if (retained) {
        await client.promises.create(id, {
          timeoutAt: rootDeadline,
          param: [],
          tags: { "workflow:fn": "workflow", "workflow:target": "workers.local" },
        });
      }
      client.register("workflow", function* (ctx) {
        yield* ctx.detached("cleanup");
        return yield* ctx.step<string>(leaf);
      });

      const handle = await client.run(id, "workflow", [], { timeoutAt: requestedDeadline });
      await expect(handle.result()).resolves.toBe("done");
      expect((await client.promises.get(id)).timeoutAt).toBe(rootDeadline);
      expect((await client.promises.get(`${id}.d0`)).timeoutAt).toBeGreaterThan(rootDeadline);
      expect((await client.promises.get(`${id}.1`)).timeoutAt).toBe(rootDeadline);
    } finally {
      await client.close();
    }
  });

  it.each(["step", "beginStep"] as const)("inherits the retained inline child's deadline through %s", async (kind) => {
    const client = Client.local();
    try {
      const id = "nested-root";
      const rootDeadline = Date.now() + 60_000;
      const childDeadline = rootDeadline - 30_000;
      await client.promises.create(`${id}.0`, {
        timeoutAt: childDeadline,
        param: [],
        tags: { "workflow:fn": "nested", "workflow:parent": id },
      });
      client.register("workflow", function* (ctx) {
        if (kind === "step") return yield* ctx.step<string>(nested);
        yield* ctx.beginStep(nested);
        return "done";
      });

      const handle = await client.run(id, "workflow", [], { timeoutAt: rootDeadline });
      await expect(handle.result()).resolves.toBe("done");
      expect(await client.promises.get(`${id}.0`)).toMatchObject({ state: "resolved", timeoutAt: childDeadline });
      expect((await client.promises.get(`${id}.0.0`)).timeoutAt).toBe(childDeadline);
    } finally {
      await client.close();
    }
  });
});
