import { describe, it, expect } from "vitest";
import type { RequestEnvelope, RequestHead, DurablePromise } from "../src/wire.js";
import { VERSION, isPending, isSettled } from "../src/wire.js";

describe("wire types", () => {
  it("VERSION constant matches protocol.rs", () => {
    expect(VERSION).toBe("2026-04-01");
  });

  it("RequestEnvelope serializes with corrId and workflow:origin in head", () => {
    const head: RequestHead = {
      corrId: "abc123",
      version: VERSION,
      "workflow:origin": "my-service",
    };

    const env: RequestEnvelope<{ id: string }> = {
      kind: "promise.get",
      head,
      data: { id: "test-promise-1" },
    };

    const json = JSON.stringify(env);
    const parsed = JSON.parse(json) as typeof env;

    expect(parsed.kind).toBe("promise.get");
    expect(parsed.head.corrId).toBe("abc123");
    expect(parsed.head.version).toBe(VERSION);
    // The colon-namespaced key must round-trip correctly.
    expect(parsed.head["workflow:origin"]).toBe("my-service");
    expect(parsed.data.id).toBe("test-promise-1");
  });

  it("RequestEnvelope omits undefined fields (no null bleed)", () => {
    const head: RequestHead = {
      corrId: "def456",
      version: VERSION,
      // workflow:origin intentionally omitted
    };

    const env: RequestEnvelope<{ id: string }> = {
      kind: "promise.create",
      head,
      data: { id: "no-origin" },
    };

    const json = JSON.stringify(env);
    // Undefined fields should not appear at all in JSON.
    expect(json).not.toContain('"workflow:origin"');
    expect(json).not.toContain('"workflow:debug_time"');
  });

  it("workflow:origin key is a literal string with colon", () => {
    const head: RequestHead = {
      corrId: "x",
      version: "v",
      "workflow:origin": "origin-value",
    };

    const json = JSON.stringify(head);
    // The key must appear verbatim; colon is part of the field name.
    expect(json).toContain('"workflow:origin":"origin-value"');
  });

  it("DurablePromise isPending / isSettled helpers work correctly", () => {
    const pending: DurablePromise = {
      id: "p1",
      state: "pending",
      param: {},
      value: {},
      tags: {},
      timeoutAt: 9999999999,
      createdAt: 1000,
    };

    const resolved: DurablePromise = {
      id: "p2",
      state: "resolved",
      param: {},
      value: { data: "cmVzdWx0" },
      tags: {},
      timeoutAt: 9999999999,
      createdAt: 1000,
      settledAt: 2000,
    };

    const rejected: DurablePromise = {
      id: "p3",
      state: "rejected",
      param: {},
      value: {},
      tags: {},
      timeoutAt: 9999999999,
      createdAt: 1000,
      settledAt: 2000,
    };

    expect(isPending(pending)).toBe(true);
    expect(isSettled(pending)).toBe(false);

    expect(isPending(resolved)).toBe(false);
    expect(isSettled(resolved)).toBe(true);

    expect(isPending(rejected)).toBe(false);
    expect(isSettled(rejected)).toBe(true);
  });

  it("RequestHead omits debug_time when absent", () => {
    const head: RequestHead = {
      corrId: "c",
      version: VERSION,
      "workflow:origin": "o",
    };
    const json = JSON.stringify(head);
    expect(json).not.toContain("debug_time");
  });

  it("DurablePromise settledAt is optional and absent when pending", () => {
    const p: DurablePromise = {
      id: "p4",
      state: "pending",
      param: {},
      value: {},
      tags: {},
      timeoutAt: 99999,
      createdAt: 1,
    };
    const json = JSON.stringify(p);
    expect(json).not.toContain("settledAt");
  });

  it("PromiseCreateData with all optional fields serializes correctly", () => {
    const data = {
      id: "my-promise",
      timeoutAt: 1234567890,
      param: { data: "dGVzdA", headers: { "content-type": "application/json" } },
      tags: { "workflow:invoke": "myFn", "user": "alice" },
    };

    const json = JSON.stringify(data);
    const parsed = JSON.parse(json) as typeof data;

    expect(parsed.id).toBe("my-promise");
    expect(parsed.timeoutAt).toBe(1234567890);
    expect(parsed.param?.data).toBe("dGVzdA");
    expect(parsed.tags?.["workflow:invoke"]).toBe("myFn");
  });
});
