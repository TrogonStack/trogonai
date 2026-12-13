/**
 * Mirrors docs/testing.md § "Trace assertions with `RecordingCollector`".
 * Run: node --experimental-transform-types docs/samples/trace-collector.ts
 */
import assert from "node:assert/strict";
import { Client } from "@durable-nats/sdk";
import type { Context, LocalOptions } from "@durable-nats/sdk";

type TraceCollector = NonNullable<LocalOptions["trace"]>;

class RecordingCollector implements TraceCollector {
  readonly events: Array<{ kind: string; id: string }> = [];

  spawn(id: string, _fn: string, _args: unknown[]): void {
    this.events.push({ kind: "spawn", id });
  }
  run(id: string): void {
    this.events.push({ kind: "run", id });
  }
  rpc(id: string): void {
    this.events.push({ kind: "rpc", id });
  }
  suspend(id: string, _awaitedIds: string[]): void {
    this.events.push({ kind: "suspend", id });
  }
  resume(id: string): void {
    this.events.push({ kind: "resume", id });
  }
  return(id: string, _value: unknown): void {
    this.events.push({ kind: "return", id });
  }
  reject(id: string, _err: unknown): void {
    this.events.push({ kind: "reject", id });
  }

  kinds(): string[] {
    return this.events.map((e) => e.kind);
  }
}

const collector = new RecordingCollector();
const client = Client.local({ group: "trace-test", trace: collector });

client.register(
  "parent",
  function* (ctx: Context, x: unknown) {
    return yield* ctx.step(async (_c, v: unknown) => (v as number) * 2, x);
  },
);

const handle = await client.workflows.start("trace-root", "parent", [5]);
await handle.result();

const kinds = collector.kinds();
assert.ok(kinds.includes("spawn"), "child was spawned");
assert.ok(kinds.includes("return"), "child and parent returned");

const spawnEvent = collector.events.find(
  (e) => e.kind === "spawn" && e.id === "trace-root.0",
);
assert.ok(spawnEvent, "child ID is deterministic");

process.stdout.write(`trace-collector sample passed: ${JSON.stringify(kinds)}\n`);
await client.close();
