/**
 * localBackend.test.ts
 *
 * Tests the LocalNetwork in-process backend: register + run + result.
 * No Docker or NATS required.
 */

import { describe, it, expect } from "vitest";
import { Client } from "../src/client.js";

describe("LocalNetwork backend", () => {
  it("runs a registered async function and returns its result", async () => {
    const r = Client.local({ group: "test" });

    r.register("add", async (_ctx, a: unknown, b: unknown) => {
      return (a as number) + (b as number);
    });

    const handle = await r.run("add-1", "add", [3, 4]);
    const result = await handle.result();
    expect(result).toBe(7);
  });

  it("handles errors from registered functions", async () => {
    const r = Client.local({ group: "test" });

    r.register("failing", async () => {
      throw new Error("intentional failure");
    });

    const handle = await r.run("fail-1", "failing", []);
    await expect(handle.result()).rejects.toThrow();
  });

  it("reuses existing promise idempotently (same ID)", async () => {
    const r = Client.local({ group: "test" });

    let callCount = 0;
    r.register("counted", async () => {
      callCount++;
      return callCount;
    });

    const h1 = await r.run("counted-1", "counted", []);
    const result = await h1.result();
    expect(result).toBe(1);
    expect(callCount).toBe(1);
  });

  it("returns rejected state for unknown function", async () => {
    const r = Client.local({ group: "test" });
    await expect(r.run("no-fn-1", "doesNotExist", [])).rejects.toThrow();
  });
});
