import { describe, it, expect } from "vitest";
import { lintSource, formatFinding } from "../src/lint.js";

const calls = (src: string) => lintSource("wf.ts", src).map((f) => f.call);

describe("determinism lint", () => {
  it("reports each nondeterministic call in a Context generator with line and replacement", () => {
    const src = [
      'import { Context } from "@durable-nats/sdk";',
      'import { readFileSync } from "node:fs";',
      "export function* wf(ctx: Context) {",
      "  const a = Date.now();",
      "  const b = new Date();",
      "  const c = Math.random();",
      "  const d = crypto.randomUUID();",
      "  const e = performance.now();",
      "  const f = process.env.HOME;",
      '  const g = readFileSync("x");',
      '  const h = fetch("http://x");',
      "  setTimeout(() => {}, 1);",
      "  return [a, b, c, d, e, f, g, h];",
      "}",
    ].join("\n");

    const findings = lintSource("wf.ts", src);

    expect(findings.map((f) => f.line)).toEqual([4, 5, 6, 7, 8, 9, 10, 11, 12]);
    expect(findings.find((f) => f.line === 4)?.replacement).toBe("yield* ctx.now()");
    expect(findings.find((f) => f.line === 6)?.replacement).toBe("yield* ctx.random()");
    expect(findings.find((f) => f.line === 12)?.replacement).toBe("yield* ctx.sleep(ms)");
    expect(formatFinding(findings[0]!)).toMatch(/^wf\.ts:4:\d+ warning .*yield\* ctx\.now\(\)$/);
  });

  it("does not flag new Date with an argument", () => {
    expect(calls("function* wf(ctx: Context) { return new Date(0); }")).toEqual([]);
  });

  it("does not flag calls outside workflow bodies", () => {
    const src = [
      "export async function helper() { return Date.now() + Math.random(); }",
      "export function* gen() { return Date.now(); }",
      "export function* other(n: number) { return Math.random(); }",
      "const step = async (ctx: Context) => fetch('x');",
    ].join("\n");
    expect(calls(src)).toEqual([]);
  });

  it("does not flag code inside ctx.step callbacks", () => {
    const src = [
      "function* wf(ctx: Context) {",
      "  const t = yield* ctx.step(async () => Date.now());",
      "  return t;",
      "}",
    ].join("\n");
    expect(calls(src)).toEqual([]);
  });

  it("finds generators passed to registration", () => {
    const src = [
      "worker.register('a', function* (c) { return Date.now(); });",
      "function* named(c) { return Math.random(); }",
      "registry.register('b', named);",
      "registry.register('c', async () => Date.now());",
    ].join("\n");
    expect(calls(src)).toEqual(["Date.now()", "Math.random()"]);
  });

  it("honors the opt-out comment above the function", () => {
    const src = [
      "// durable-nats-allow-nondeterminism",
      "export function* a(ctx: Context) { return Date.now(); }",
      "",
      "// durable-nats-allow-nondeterminism",
      "export const b = function* (ctx: Context) { return Date.now(); };",
      "",
      "export function* c(ctx: Context) { return Date.now(); }",
    ].join("\n");
    const findings = lintSource("wf.ts", src);
    expect(findings.map((f) => f.line)).toEqual([7]);
  });

  it("reports UUID generation from crypto and the uuid package", () => {
    const src = [
      'import * as nodeCrypto from "node:crypto";',
      'import cryptoDefault from "node:crypto";',
      'import { randomUUID } from "node:crypto";',
      'import { randomUUID as makeId } from "crypto";',
      'import { v1, v4 as makeV4, v6, v7 } from "uuid";',
      'import * as uuids from "uuid";',
      "export function* wf(ctx: Context) {",
      "  const a = crypto.randomUUID();",
      "  const b = globalThis.crypto.randomUUID();",
      "  const c = randomUUID();",
      "  const d = makeId();",
      "  const e = nodeCrypto.randomUUID();",
      "  const f = cryptoDefault.randomUUID();",
      "  const g = v1();",
      "  const h = makeV4();",
      "  const i = v6();",
      "  const j = v7();",
      "  const k = uuids.v4();",
      "  return [a, b, c, d, e, f, g, h, i, j, k];",
      "}",
    ].join("\n");

    const findings = lintSource("wf.ts", src);

    expect(findings.map((f) => f.line)).toEqual([8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18]);
    for (const finding of findings) expect(finding.replacement).toBe("yield* ctx.uuid()");
  });

  it("does not flag the recorded uuid helper", () => {
    const src = [
      "export function* wf(ctx: Context) {",
      "  const id = yield* ctx.uuid();",
      "  return id;",
      "}",
    ].join("\n");

    expect(calls(src)).toEqual([]);
  });

  it("does not follow UUID generation into a helper in another module", () => {
    const src = [
      'import { v4 as makeId } from "uuid";',
      "export function newRequestId() { return makeId(); }",
      "export function* wf(ctx: Context) {",
      "  const id = newRequestId();",
      "  yield* ctx.step(remember, id);",
      "  return id;",
      "}",
    ].join("\n");

    expect(calls(src)).toEqual([]);
  });

  it("reports direct reads of the worker-local attempt counters", () => {
    const src = [
      "export function* wf(ctx: Context) {",
      "  if (ctx.retryAttempt === 0) {",
      "    return yield* ctx.step(first);",
      "  }",
      "  return ctx.attempt;",
      "}",
    ].join("\n");

    const findings = lintSource("wf.ts", src);
    expect(findings.map((finding) => finding.call)).toEqual(["ctx.retryAttempt", "ctx.attempt"]);
    expect(findings.map((finding) => finding.line)).toEqual([2, 5]);
    for (const finding of findings) {
      expect(finding.message).toContain("worker-local");
      expect(finding.replacement).toContain("telemetry");
    }
  });

  it("honors the opt-out for attempt-counter telemetry", () => {
    const src = [
      "// durable-nats-allow-nondeterminism",
      "export function* wf(ctx: Context) {",
      "  return ctx.retryAttempt;",
      "}",
    ].join("\n");

    expect(calls(src)).toEqual([]);
  });

  it("does not follow an attempt-counter read into a helper", () => {
    const src = [
      "export function readAttempt(ctx: Context) {",
      "  return ctx.retryAttempt;",
      "}",
      "export function* wf(ctx: Context) {",
      "  return readAttempt(ctx);",
      "}",
    ].join("\n");

    expect(calls(src)).toEqual([]);
  });
});
