import { describe, expect, it } from "vitest";
import {
  PayloadProtection,
  ProtectedCodec,
  canonicalEncode,
  base64UrlEncode,
} from "../src/index.js";

const ORIGIN = "orders";

function key(value: number): Uint8Array {
  return new Uint8Array(32).fill(value);
}

function codec(): ProtectedCodec {
  return new ProtectedCodec(ORIGIN, new PayloadProtection({
    origins: {
      [ORIGIN]: {
        current: "k2",
        keys: {
          k1: { encryptionKey: key(1), fingerprintKey: key(2), readOnly: true },
          k2: { encryptionKey: key(3), fingerprintKey: key(4) },
        },
      },
    },
  }));
}

function expectForbidden(error: unknown): void {
  expect(error).toMatchObject({
    name: "UnsupportedEnvelope",
    reason: "forbidden_clear_metadata",
  });
}

describe("protected metadata validation gaps", () => {
  it("rejects a protected worker target containing a fragment marker", () => {
    const protectedCodec = codec();
    try {
      protectedCodec.validateTags({ "workflow:target": "workers.orders#frag" });
      throw new Error("expected target validation to fail");
    } catch (error) {
      expectForbidden(error);
    }
  });

  it("rejects an unknown protected scope tag value", () => {
    const protectedCodec = codec();
    try {
      protectedCodec.validateTags({ "workflow:scope": "elsewhere" });
      throw new Error("expected scope validation to fail");
    } catch (error) {
      expectForbidden(error);
    }
  });

  it("rejects an unknown protected marker tag value", () => {
    const protectedCodec = codec();
    try {
      protectedCodec.validateTags({ "workflow:marker": "done" });
      throw new Error("expected marker validation to fail");
    } catch (error) {
      expectForbidden(error);
    }
  });

  it("rejects an authenticated rejected Value without workflow:error", async () => {
    const protectedCodec = codec();
    const sealed = protectedCodec.sealBytes(
      canonicalEncode({ name: "Error", message: "missing classification" }),
      {
        promiseId: "run",
        field: "value",
        nonce: new Uint8Array(12),
      },
    );
    try {
      await protectedCodec.decodeAsync(sealed.value, {
        promiseId: "run",
        field: "value",
        outcome: "rejected",
      });
      throw new Error("expected the rejected read to fail");
    } catch (error) {
      expectForbidden(error);
    }
  });

  it("rejects workflow:error on a param Value during a protected read", async () => {
    const protectedCodec = codec();
    const sealed = await protectedCodec.encodeAsync(null, {
      promiseId: "run",
      field: "param",
    });
    const tampered = {
      ...sealed,
      headers: { ...sealed.headers, "workflow:error": "application" },
    };
    try {
      await protectedCodec.decodeAsync(tampered, {
        promiseId: "run",
        field: "param",
      });
      throw new Error("expected the param read to fail");
    } catch (error) {
      expectForbidden(error);
    }
  });

  it("reports a short authentication tag as invalid_envelope", async () => {
    const protectedCodec = codec();
    const sealed = protectedCodec.sealBytes(
      canonicalEncode({ name: "Error", message: "short tag" }),
      {
        promiseId: "run",
        field: "value",
        nonce: new Uint8Array(12),
        extraHeaders: { "workflow:error": "application" },
      },
    );
    const envelope = JSON.parse(
      Buffer.from(sealed.value.data!, "base64url").toString("utf8"),
    ) as { tag: string };
    envelope.tag = base64UrlEncode(new Uint8Array(15).fill(7));
    const tampered = {
      ...sealed.value,
      data: base64UrlEncode(Buffer.from(JSON.stringify(envelope), "utf8")),
    };
    try {
      await protectedCodec.decodeAsync(tampered, {
        promiseId: "run",
        field: "value",
        outcome: "rejected",
      });
      throw new Error("expected the short tag to fail");
    } catch (error) {
      expect(error).toMatchObject({
        name: "UnsupportedEnvelope",
        reason: "invalid_envelope",
      });
    }
  });
});

describe("protected compensation tag validation", () => {
  const validRetry = JSON.stringify({
    maxAttempts: "infinity",
    baseDelayMs: 0,
    maxDelayMs: 2 ** 53 - 1,
    multiplier: 1,
    jitter: false,
  });

  it("accepts the compensation tags with their contract shapes", () => {
    const protectedCodec = codec();
    expect(() => protectedCodec.validateTags({
      "workflow:compensation": "true",
      "workflow:compensation-action": `compensation-action-v1:${"a".repeat(64)}`,
      "workflow:compensation-idempotent": "false",
      "workflow:compensation-retry": validRetry,
    })).not.toThrow();
  });

  it("rejects invalid compensation tag shapes and values", () => {
    const protectedCodec = codec();
    const invalidTags: Record<string, string>[] = [
      { "workflow:compensation": "false" },
      { "workflow:compensation-action": "" },
      { "workflow:compensation-action": "a".repeat(257) },
      { "workflow:compensation-action": "bad\u0000action" },
      { "workflow:compensation-action": "bad\naction" },
      { "workflow:compensation-idempotent": "yes" },
      { "workflow:compensation-retry": "[]" },
      { "workflow:compensation-retry": "{}" },
      {
        "workflow:compensation-retry": JSON.stringify({
          maxAttempts: 0,
          baseDelayMs: 0,
          maxDelayMs: 1,
          multiplier: 1,
          jitter: false,
        }),
      },
      {
        "workflow:compensation-retry": JSON.stringify({
          maxAttempts: 1,
          baseDelayMs: -1,
          maxDelayMs: 1,
          multiplier: 1,
          jitter: false,
        }),
      },
      {
        "workflow:compensation-retry": JSON.stringify({
          maxAttempts: 1,
          baseDelayMs: 0,
          maxDelayMs: 1,
          multiplier: 0.5,
          jitter: false,
        }),
      },
      {
        "workflow:compensation-retry": JSON.stringify({
          maxAttempts: 1,
          baseDelayMs: 0,
          maxDelayMs: 1,
          multiplier: 1,
          jitter: "no",
        }),
      },
      {
        "workflow:compensation-retry": JSON.stringify({
          maxAttempts: 1,
          baseDelayMs: 0,
          maxDelayMs: 1,
          multiplier: 1,
          jitter: false,
          zzz: true,
        }),
      },
      { "workflow:compensation-retry": `{"maxAttempts":1,"baseDelayMs":0,"maxDelayMs":1,"multiplier":1,"jitter":false,"pad":"${"x".repeat(260)}"}` },
    ];
    for (const tags of invalidTags) {
      try {
        protectedCodec.validateTags(tags);
        throw new Error(`expected ${JSON.stringify(tags)} to fail`);
      } catch (error) {
        expectForbidden(error);
      }
    }
  });
});

describe("compensation unknown evidence", () => {
  it("bounds writer evidence and ignores invalid marker evidence", async () => {
    const {
      compensationUnknownFailure,
      compensationUnknownFromFailure,
    } = await import("../src/compensation.js");
    expect(() => compensationUnknownFailure("message", "x".repeat(2049))).toThrow();
    expect(() => compensationUnknownFailure("message", "bad\u0000evidence")).toThrow();
    expect(compensationUnknownFailure("message", "ok")).toEqual({
      name: "CompensationActionUnknownError",
      message: "message",
      detail: { compensationOutcome: "unknown", evidence: "ok" },
    });
    expect(compensationUnknownFromFailure({
      detail: { compensationOutcome: "unknown", evidence: "x".repeat(2049) },
    })).toEqual({ unknown: true });
    expect(compensationUnknownFromFailure({
      detail: { compensationOutcome: "unknown", evidence: 7 },
    })).toEqual({ unknown: true });
    expect(compensationUnknownFromFailure({
      detail: { compensationOutcome: "failed", evidence: "ok" },
    })).toEqual({ unknown: false });
  });
});

describe("worker subject encoding", () => {
  it("percent-encodes only authority and wildcard characters", async () => {
    const { workerSubject } = await import("../src/index.js");
    expect(workerSubject("orders@staging")).toBe("workers.orders%40staging");
    expect(workerSubject("team:orders/eu?x#y")).toBe(
      "workers.team%3Aorders%2Feu%3Fx%23y",
    );
    expect(workerSubject("a b*>")).toBe("workers.a%20b%2A%3E");
    expect(workerSubject("a%40b")).toBe("workers.a%2540b");
    expect(workerSubject("a+b!$&'(),;_~-")).toBe("workers.a+b!$&'(),;_~-");
    expect(workerSubject("orders.eu")).toBe("workers.orders.eu");
  });
});

describe("restore receipts", () => {
  it("lists aliases referenced only by workflow:args fingerprints", async () => {
    const { restoreReceipt } = await import("../src/index.js");
    const current = codec();
    const old = new ProtectedCodec(ORIGIN, new PayloadProtection({
      origins: {
        [ORIGIN]: {
          current: "k1",
          keys: {
            k1: { encryptionKey: key(1), fingerprintKey: key(2) },
          },
        },
      },
    }));
    const param = await current.encodeAsync([], {
      promiseId: "run",
      field: "param",
    });
    const oldFingerprint = old.fingerprint([]);
    const receipt = restoreReceipt(
      ORIGIN,
      [{ field: "param", value: param }],
      { "workflow:args": oldFingerprint },
    ) as { requiredKeys: Array<Record<string, unknown>> };
    const byAlias = new Map(
      receipt.requiredKeys.map((entry) => [entry["alias"] as string, entry]),
    );
    expect(byAlias.get("k1")).toMatchObject({
      purposes: ["fingerprint"],
      envelopeVersions: [],
      algorithms: [],
    });
    expect(byAlias.get("k2")).toMatchObject({
      purposes: ["decrypt", "fingerprint"],
      envelopeVersions: [1],
      algorithms: ["A256GCM"],
    });
  });
});

describe("protected local children", () => {
  it("passes canonical argument values to detached children", async () => {
    const { FunctionRegistry, LocalNetwork, Worker, workerSubject } = await import(
      "../src/index.js"
    );
    const { VERSION } = await import("../src/wire.js");
    const { vi } = await import("vitest");
    const seen: unknown[] = [];
    const network = new LocalNetwork();
    const protectedCodec = codec();
    const registry = new FunctionRegistry();
    const child = (_ctx: unknown, value: unknown) => {
      seen.push(value);
      return value;
    };
    const worker = Worker.createLocal(network, ORIGIN, "worker", {
      ttl: 2_000,
      payloadProtection: new PayloadProtection({
        origins: {
          [ORIGIN]: {
            current: "k2",
            keys: {
              k1: { encryptionKey: key(1), fingerprintKey: key(2), readOnly: true },
              k2: { encryptionKey: key(3), fingerprintKey: key(4) },
            },
          },
        },
      }),
    });
    worker.register("child", child);
    worker.register("workflow", function* (ctx: import("../src/index.js").Context) {
      yield* ctx.detached(child, -0);
      return "started";
    });
    await worker.start();
    const param = await protectedCodec.encodeAsync([], {
      promiseId: "run",
      field: "param",
    });
    const response = await network.send<unknown, { task: { version: number } }>({
      kind: "task.create",
      head: { corrId: "", version: "" },
      data: {
        pid: "seeder",
        ttl: 30_000,
        action: {
          kind: "promise.create",
          head: { corrId: "", version: VERSION },
          data: {
            id: "run",
            timeoutAt: Date.now() + 60_000,
            param,
            tags: {
              "workflow:fn": "workflow",
              "workflow:target": workerSubject(ORIGIN),
            },
          },
        },
      },
    });
    await network.send({
      kind: "task.release",
      head: { corrId: "", version: "" },
      data: { id: "run", version: response.data.task.version },
    });
    network.publish(workerSubject(ORIGIN), new TextEncoder().encode(JSON.stringify({
      kind: "execute",
      head: { serverUrl: "" },
      data: { task: { id: "run", version: response.data.task.version } },
    })));
    await vi.waitFor(async () => {
      const child = await network.send<{
        id: string;
      }, {
        promise: { state: string };
      }>({
        kind: "promise.get",
        head: { corrId: "", version: "" },
        data: { id: "run.d0" },
      });
      expect(child.data.promise.state).toBe("pending");
    });
    const childTask = (network as unknown as {
      tasks: Map<string, { version: number }>;
    }).tasks.get("run.d0");
    expect(childTask).toBeDefined();
    await network.send({
      kind: "task.release",
      head: { corrId: "", version: "" },
      data: { id: "run.d0", version: childTask!.version },
    });
    await vi.waitFor(async () => {
      const child = await network.send<{
        id: string;
      }, {
        promise: { state: string };
      }>({
        kind: "promise.get",
        head: { corrId: "", version: "" },
        data: { id: "run.d0" },
      });
      expect(child.data.promise.state).toBe("resolved");
    });
    expect(seen).toHaveLength(1);
    expect(Object.is(seen[0], -0)).toBe(false);
    expect(seen[0]).toBe(0);
    await worker.stop();
  });

  it("passes canonical argument values to inline children", async () => {
    const { Context, FunctionRegistry, LocalNetwork, runCoroutine } = await import(
      "../src/index.js"
    );
    const seen: unknown[] = [];
    const network = new LocalNetwork();
    const protectedCodec = codec();
    const registry = new FunctionRegistry();
    const child = (_ctx: unknown, value: unknown) => {
      seen.push(value);
      return value;
    };
    registry.register("child", child);
    const workflow = function* (ctx: import("../src/index.js").Context) {
      return yield* ctx.step(child, -0);
    };
    const context = new Context({
      corrId: "run",
      network,
      codec: protectedCodec,
      pid: "pid",
      ttl: 1_000,
      group: ORIGIN,
      registry,
    });
    const result = await runCoroutine("run", workflow(context), {
      network,
      codec: protectedCodec,
      pid: "pid",
      ttl: 1_000,
      group: ORIGIN,
      registry,
    });
    if (result.type === "error") throw result.error;
    expect(result.type).toBe("done");
    expect(seen).toHaveLength(1);
    expect(Object.is(seen[0], -0)).toBe(false);
    expect(seen[0]).toBe(0);
  });

  it("returns the decoded retained settlement to the parent", async () => {
    const { Context, FunctionRegistry, LocalNetwork, runCoroutine } = await import(
      "../src/index.js"
    );
    const network = new LocalNetwork();
    const protectedCodec = codec();
    const registry = new FunctionRegistry();
    const child = () => -0;
    registry.register("child", child);
    const workflow = function* (ctx: import("../src/index.js").Context) {
      return yield* ctx.step(child);
    };
    const context = new Context({
      corrId: "run",
      network,
      codec: protectedCodec,
      pid: "pid",
      ttl: 1_000,
      group: ORIGIN,
      registry,
    });
    const result = await runCoroutine("run", workflow(context), {
      network,
      codec: protectedCodec,
      pid: "pid",
      ttl: 1_000,
      group: ORIGIN,
      registry,
    });
    expect(result.type).toBe("done");
    if (result.type === "done") {
      expect(Object.is(result.value, -0)).toBe(false);
      expect(result.value).toBe(0);
    }
  });
});
