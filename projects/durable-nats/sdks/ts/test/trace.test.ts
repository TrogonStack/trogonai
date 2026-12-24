/**
 * trace.test.ts
 *
 * Verifies that the TraceCollector interface receives the correct events
 * during a full nested-run workflow.
 *
 * Uses LocalNetwork; no Docker required.
 */

import { describe, it, expect } from "vitest";
import type { TraceCollector } from "../src/trace.js";
import { Client } from "../src/client.js";
import type { Context } from "../src/context.js";

/** Records every trace event for assertion. */
class RecordingCollector implements TraceCollector {
  readonly events: Array<{ kind: string; id: string; extra?: unknown }> = [];

  spawn(id: string, fn: string, args: unknown[]): void {
    this.events.push({ kind: "spawn", id, extra: { fn, args } });
  }

  run(id: string): void {
    this.events.push({ kind: "run", id });
  }

  rpc(id: string): void {
    this.events.push({ kind: "rpc", id });
  }

  suspend(id: string, awaitedIds: string[]): void {
    this.events.push({ kind: "suspend", id, extra: { awaitedIds } });
  }

  resume(id: string): void {
    this.events.push({ kind: "resume", id });
  }

  return(id: string, value: unknown): void {
    this.events.push({ kind: "return", id, extra: { value } });
  }

  reject(id: string, err: unknown): void {
    this.events.push({ kind: "reject", id, extra: { err } });
  }

  kinds(): string[] {
    return this.events.map((e) => e.kind);
  }

  ids(): string[] {
    return this.events.map((e) => e.id);
  }
}

describe("TraceCollector", () => {
  it("fires spawn/run/return events on a nested-run workflow", async () => {
    const collector = new RecordingCollector();
    const r = Client.local({ group: "trace-test", trace: collector });

    function* inner(_ctx: Context, x: unknown): Generator<unknown, number, unknown> {
      return (x as number) * 2;
    }

    function* outer(ctx: Context, x: unknown): Generator<unknown, number, unknown> {
      const result: number = yield* ctx.run(
        inner as unknown as (ctx: Context, ...args: unknown[]) => number,
        x,
      );
      return result + 1;
    }

    r.register("outer", outer as unknown as (ctx: unknown, ...args: unknown[]) => unknown);

    const handle = await r.run("trace-root", "outer", [5]);
    const result = await handle.result();

    expect(result).toBe(11); // 5*2 + 1

    // The trace should have emitted at minimum: run for root, spawn for child,
    // run for child, return for child, return for root.
    const kinds = collector.kinds();
    expect(kinds).toContain("run");
    expect(kinds).toContain("spawn");
    expect(kinds).toContain("return");

    // The root "run" event should appear with the root promise ID.
    const rootRunEvent = collector.events.find((e) => e.kind === "run" && e.id === "trace-root");
    expect(rootRunEvent).toBeDefined();

    // A spawn event should reference the child ID "trace-root.0".
    const spawnEvent = collector.events.find((e) => e.kind === "spawn" && e.id === "trace-root.0");
    expect(spawnEvent).toBeDefined();

    // Return events should appear for both root and child.
    const returnIds = collector.events
      .filter((e) => e.kind === "return")
      .map((e) => e.id);
    expect(returnIds).toContain("trace-root.0");
    expect(returnIds).toContain("trace-root");
  });

  it("fires reject event when the function throws", async () => {
    const collector = new RecordingCollector();
    const r = Client.local({ group: "trace-error-test", trace: collector });

    r.register("boom", async () => {
      throw new Error("kaboom");
    });

    const handle = await r.run("trace-err-root", "boom", []);
    await expect(handle.result()).rejects.toThrow();

    const kinds = collector.kinds();
    expect(kinds).toContain("reject");
  });
});
