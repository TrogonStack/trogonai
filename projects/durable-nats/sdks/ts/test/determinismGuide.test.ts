import { randomUUID } from "node:crypto";
import { describe, expect, it } from "vitest";
import { Context } from "../src/context.js";
import { NondeterminismError } from "../src/index.js";
import { lintSource } from "../src/lint.js";
import { FunctionRegistry } from "../src/registry.js";
import { SpyNetwork, attempt, getPromise, runToSettlement } from "./helpers/replayHarness.js";

const UUID_V4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

function registryWith(fn: unknown): FunctionRegistry {
  const registry = new FunctionRegistry();
  registry.register("wf", fn as (...args: unknown[]) => unknown);
  return registry;
}

async function remember(_ctx: Context, value: unknown): Promise<unknown> {
  return value;
}

function* safeUuid(ctx: Context) {
  const requestId = yield* ctx.uuid();
  return requestId;
}

function* twoUuids(ctx: Context) {
  const first = yield* ctx.uuid();
  const second = yield* ctx.uuid();
  return [first, second];
}

function leafEffect(_ctx: Context, value: unknown): string {
  return `leaf:${String(value)}`;
}

function* childWorkflow(ctx: Context, prefix: string) {
  const requestId = yield* ctx.uuid();
  return yield* ctx.step(leafEffect, `${prefix}:${requestId}`);
}

function* parentWorkflow(ctx: Context) {
  return yield* ctx.step(childWorkflow, "child");
}

function ambientUuidValue(): string {
  return randomUUID();
}

function* helperHiddenUuid(ctx: Context) {
  const requestId = ambientUuidValue();
  yield* ctx.step(remember, requestId);
  return requestId;
}

describe("determinism guide", () => {
  it("replays the safe UUID example from the journal", async () => {
    const network = new SpyNetwork();
    const first = await runToSettlement(network, registryWith(safeUuid), "guide-safe", "wf");

    const replay = await attempt(network, registryWith(safeUuid), "guide-safe", "wf");

    expect(replay).toEqual(first);
    expect((first as { type: "done"; value: string }).value).toMatch(UUID_V4);
  });

  it("records different UUIDs for two operations in one run", async () => {
    const network = new SpyNetwork();

    const result = await runToSettlement(network, registryWith(twoUuids), "guide-two", "wf");

    const [first, second] = (result as { type: "done"; value: [string, string] }).value;
    expect(first).toMatch(UUID_V4);
    expect(second).toMatch(UUID_V4);
    expect(second).not.toBe(first);
  });

  it("replays a nested orchestrating child and its leaf effect", async () => {
    const network = new SpyNetwork();
    const first = await runToSettlement(network, registryWith(parentWorkflow), "guide-nested", "wf");

    const replay = await attempt(network, registryWith(parentWorkflow), "guide-nested", "wf");

    expect(replay).toEqual(first);
    const value = (first as { type: "done"; value: string }).value;
    expect(value).toMatch(/^leaf:child:/);
    expect(value.slice("leaf:child:".length)).toMatch(UUID_V4);
    expect((await getPromise(network, "guide-nested.0"))?.tags["workflow:fn"]).toBe("childWorkflow");
    expect((await getPromise(network, "guide-nested.0.0"))?.tags["workflow:fn"]).toBe("durable-nats:uuid");
    expect((await getPromise(network, "guide-nested.0.1"))?.tags["workflow:fn"]).toBe("leafEffect");
  });

  it("flags a direct ambient UUID and names the recorded helper", () => {
    const source = [
      'import { randomUUID } from "node:crypto";',
      "export function* wf(ctx: Context) {",
      "  const requestId = randomUUID();",
      "  yield* ctx.step(remember, requestId);",
      "  return requestId;",
      "}",
    ].join("\n");

    const findings = lintSource("wf.ts", source);

    expect(findings).toHaveLength(1);
    expect(findings[0]).toMatchObject({
      line: 3,
      call: "randomUUID()",
      replacement: "yield* ctx.uuid()",
    });
  });

  it("does not see a UUID generated in a helper function", () => {
    const source = [
      'import { v4 as makeId } from "uuid";',
      "export function newRequestId() { return makeId(); }",
      "export function* wf(ctx: Context) {",
      "  const requestId = newRequestId();",
      "  yield* ctx.step(remember, requestId);",
      "  return requestId;",
      "}",
    ].join("\n");

    expect(lintSource("wf.ts", source)).toEqual([]);
  });

  it("diagnoses a helper-generated UUID at replay", async () => {
    const network = new SpyNetwork();
    await runToSettlement(network, registryWith(helperHiddenUuid), "guide-hidden", "wf");

    const error = (await attempt(
      network,
      registryWith(helperHiddenUuid),
      "guide-hidden",
      "wf",
    ).catch((e: unknown) => e)) as NondeterminismError;

    expect(error).toBeInstanceOf(NondeterminismError);
    expect(error.childId).toBe("guide-hidden.0");
    expect(error.mismatch.kind).toBe("args");
  });
});
