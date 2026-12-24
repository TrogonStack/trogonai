/**
 * retry.test.ts
 *
 * Tests retry policy: function throws twice then succeeds; assert 3 attempts.
 * Uses LocalNetwork; no Docker required.
 */

import { describe, it, expect } from "vitest";
import { Client } from "../src/client.js";
import { Constant } from "../src/retry.js";

describe("retry policy", () => {
  it("retries a failing function and succeeds on the third attempt", async () => {
    const r = Client.local({ group: "retry-test" });

    let attempts = 0;

    r.register(
      "flaky",
      async () => {
        attempts++;
        if (attempts < 3) {
          throw new Error(`attempt ${attempts} failed`);
        }
        return `success on attempt ${attempts}`;
      },
      {
        retry: new Constant({ maxAttempts: 5, delayMs: 0 }),
      },
    );

    const handle = await r.run("flaky-1", "flaky", []);
    const result = await handle.result();
    expect(attempts).toBe(3);
    expect(result).toBe("success on attempt 3");
  });

  it("reports failure after exhausting max attempts", async () => {
    const r = Client.local({ group: "retry-exhaust" });

    let attempts = 0;

    r.register(
      "alwaysFails",
      async () => {
        attempts++;
        throw new Error("always fails");
      },
      {
        retry: new Constant({ maxAttempts: 2, delayMs: 0 }),
      },
    );

    const handle = await r.run("exhaust-1", "alwaysFails", []);
    await expect(handle.result()).rejects.toThrow();
    expect(attempts).toBe(2);
  });

  it("Constant retry policy returns correct delays", () => {
    const p = new Constant({ maxAttempts: 3, delayMs: 100 });
    expect(p.nextDelayMs(0)).toBe(0);
    expect(p.nextDelayMs(1)).toBe(100);
    expect(p.nextDelayMs(2)).toBe(100);
    expect(p.nextDelayMs(3)).toBeNull();
  });

  it("retries a generator function and succeeds on the third attempt", async () => {
    const r = Client.local({ group: "retry-gen" });

    let attempts = 0;

    r.register(
      "flakyGen",
      function* () {
        attempts++;
        if (attempts < 3) {
          throw new Error(`gen attempt ${attempts} failed`);
        }
        return `gen success on attempt ${attempts}`;
      },
      {
        retry: new Constant({ maxAttempts: 5, delayMs: 0 }),
      },
    );

    const handle = await r.run("flaky-gen-1", "flakyGen", []);
    const result = await handle.result();
    expect(attempts).toBe(3);
    expect(result).toBe("gen success on attempt 3");
  });

  it("Exponential retry policy returns growing delays", async () => {
    const { Exponential } = await import("../src/retry.js");
    const p = new Exponential({ maxAttempts: 4, baseDelayMs: 100, multiplier: 2 });
    expect(p.nextDelayMs(0)).toBe(0);
    const d1 = p.nextDelayMs(1);
    const d2 = p.nextDelayMs(2);
    expect(d1).toBeGreaterThan(0);
    expect(d2).toBeGreaterThan(d1!);
    expect(p.nextDelayMs(4)).toBeNull();
  });
});
