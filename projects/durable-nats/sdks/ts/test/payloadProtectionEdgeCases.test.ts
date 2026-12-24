import { describe, expect, it } from "vitest";
import {
  Client,
  Context,
  FunctionRegistry,
  KeyNotFound,
  LocalNetwork,
  Never,
  PayloadProtection,
  ProtectedCodec,
  UnsupportedEnvelope,
  base64UrlEncode,
  redactedReplayPendingSummary,
  redactedReplayReport,
  replay,
  replayPending,
  runCoroutine,
  type Effect,
  type ReplayReport,
} from "../src/index.js";

const ORIGIN = "orders";

function key(value: number): Uint8Array {
  return new Uint8Array(32).fill(value);
}

function config(failureStacks = false): PayloadProtection {
  return new PayloadProtection({
    origins: {
      [ORIGIN]: {
        current: "k2",
        keys: {
          k1: { encryptionKey: key(1), fingerprintKey: key(2), readOnly: true },
          k2: { encryptionKey: key(3), fingerprintKey: key(4) },
        },
      },
    },
    failureStacks,
  });
}

function codec(protection: PayloadProtection = config()): ProtectedCodec {
  return new ProtectedCodec(ORIGIN, protection);
}

function clientNetwork(client: Client): LocalNetwork {
  return (client as unknown as { network: LocalNetwork }).network;
}

describe("protected payload edge cases", () => {
  it("writes valid protected defaults for resolve and reject", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: config() });
    const protectedCodec = codec();
    await client.promises.create("resolved", { timeoutAt: Date.now() + 60_000 });
    await client.promises.resolve("resolved");
    const resolved = await client.promises.get("resolved");
    await expect(protectedCodec.decodeAsync(resolved.value, {
      promiseId: "resolved",
      field: "value",
      outcome: "resolved",
    })).resolves.toBeNull();

    await client.promises.create("rejected", { timeoutAt: Date.now() + 60_000 });
    await client.promises.reject("rejected");
    const rejected = await client.promises.get("rejected");
    expect(rejected.value.headers?.["workflow:error"]).toBe("application");
    const failure = await protectedCodec.decodeAsync(rejected.value, {
      promiseId: "rejected",
      field: "value",
      outcome: "rejected",
    }) as { name: string; message: string };
    expect(typeof failure.name).toBe("string");
    expect(typeof failure.message).toBe("string");
    await client.close();
  });

  it("does not decode protocol timeout and cancellation settlements", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: config() });
    for (const state of ["rejected_timedout", "rejected_canceled"] as const) {
      const id = `run-${state}`;
      const handle = await client.promises.create(id, {
        timeoutAt: Date.now() + 60_000,
      });
      const network = clientNetwork(client);
      const stored = await client.promises.get(id);
      const map = (network as unknown as { promises: Map<string, typeof stored> }).promises;
      map.set(id, { ...stored, state, value: {} });
      await expect(handle.result({ timeoutMs: 1_000 })).rejects.toThrow(state);
      await expect(handle.result({ timeoutMs: 1_000 })).rejects.not.toBeInstanceOf(
        UnsupportedEnvelope,
      );
    }
    await client.close();
  });

  it("uses only name and message in protected failure messages", async () => {
    const protection = config(true);
    const protectedCodec = codec(protection);
    const client = Client.local({ group: ORIGIN, payloadProtection: protection });
    const handle = await client.promises.create("run", {
      timeoutAt: Date.now() + 60_000,
    });
    const failure = await protectedCodec.encodeFailure(
      new Error("secret-message"),
      { promiseId: "run", field: "value" },
    );
    await clientNetwork(client).send({
      kind: "promise.settle",
      head: { corrId: "", version: "" },
      data: { id: "run", state: "rejected", value: failure },
    });
    const error = await handle.result({ timeoutMs: 1_000 }).catch((caught: unknown) => caught);
    expect(String(error)).toContain("Error");
    expect(String(error)).toContain("secret-message");
    expect(String(error)).not.toContain("stack");
    expect(String(error)).not.toContain(" at ");
    await client.close();
  });

  it("marks a damaged protected child as corrupt during batch replay", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: config() });
    const protectedCodec = codec();
    await client.promises.create("run", {
      timeoutAt: Date.now() + 60_000,
      param: [],
      tags: { "workflow:fn": "workflow" },
    });
    const childParam = await protectedCodec.encodeAsync([], {
      promiseId: "run.0",
      field: "param",
    });
    const childValue = await protectedCodec.encodeAsync("child", {
      promiseId: "run.0",
      field: "value",
      outcome: "resolved",
    });
    const envelope = JSON.parse(
      Buffer.from(childValue.data!, "base64url").toString("utf8"),
    ) as { ciphertext: string };
    envelope.ciphertext = `${envelope.ciphertext.startsWith("A") ? "B" : "A"}${envelope.ciphertext.slice(1)}`;
    const tampered = {
      ...childValue,
      data: base64UrlEncode(Buffer.from(JSON.stringify(envelope), "utf8")),
    };
    const network = clientNetwork(client);
    await network.send({
      kind: "promise.create",
      head: { corrId: "", version: "" },
      data: {
        id: "run.0",
        timeoutAt: Date.now() + 60_000,
        param: childParam,
        tags: {
          "workflow:fn": "childFn",
          "workflow:parent": "run",
          "workflow:branch": "run.0",
        },
      },
    });
    await network.send({
      kind: "promise.settle",
      head: { corrId: "", version: "" },
      data: { id: "run.0", state: "resolved", value: tampered },
    });
    const registry = new FunctionRegistry();
    const childFn = () => "child";
    registry.register("childFn", childFn);
    registry.register("workflow", function* (ctx: Context): Generator<Effect, unknown, unknown> {
      return yield* ctx.step(childFn);
    });
    const summary = await replayPending({
      network,
      registry,
      fnName: "workflow",
      payloadProtection: config(),
      origin: ORIGIN,
    });
    expect(summary.counts.corrupt).toBe(1);
    expect(summary.safeToDeploy).toBe(false);
    await client.close();
  });

  it("does not wrap version marker protection errors as store outages", async () => {
    const network = new LocalNetwork();
    const protectedCodec = codec();
    const registry = new FunctionRegistry();
    const workflow = function* (ctx: Context): Generator<Effect, unknown, unknown> {
      return yield* ctx.version("bad\nchange", 1);
    };
    const context = new Context({
      corrId: "version-run",
      network,
      codec: protectedCodec,
      pid: "pid",
      ttl: 1_000,
      group: ORIGIN,
      registry,
    });
    await expect(runCoroutine("version-run", workflow(context), {
      network,
      codec: protectedCodec,
      pid: "pid",
      ttl: 1_000,
      group: ORIGIN,
      registry,
    })).rejects.toMatchObject({ reason: "forbidden_clear_metadata" });
  });

  it("keeps validated protection mappings read-only", () => {
    const keys = {
      k2: { encryptionKey: key(3), fingerprintKey: key(4) },
    };
    const protection = new PayloadProtection({
      origins: { [ORIGIN]: { current: "k2", keys } },
    });
    expect(Object.isFrozen(protection.origins)).toBe(true);
    expect(Object.isFrozen(protection.origins[ORIGIN]!.keys)).toBe(true);
    expect(() => {
      (protection.origins as Record<string, unknown>)[ORIGIN] = protection.origins[ORIGIN];
    }).toThrow();
    keys.k2 = { encryptionKey: key(9), fingerprintKey: key(9) };
    expect([...protection.origins[ORIGIN]!.keys.k2!.encryptionKey]).toEqual([...key(3)]);
  });

  it("keeps clear replay reports unchanged", async () => {
    const network = new LocalNetwork();
    const registry = new FunctionRegistry();
    const workflow = function* () {
      return "visible";
    };
    registry.register("workflow", workflow);
    const client = Client.local({ group: ORIGIN });
    client.register("workflow", workflow);
    const handle = await client.workflows.start("clear-run", "workflow", []);
    await handle.result();
    const report = await replay({
      network: clientNetwork(client),
      registry,
      rootId: "clear-run",
    });
    expect(JSON.stringify(report)).toContain("visible");
    expect(JSON.stringify(report)).not.toContain("redacted");
    await client.close();
  });

  it("redacts failed protected reports and unprotected reports inside summaries", () => {
    const failed: ReplayReport = {
      rootId: "run",
      fnName: "workflow",
      calls: [],
      outcome: { type: "failed", error: "failure-secret", matchesStored: true },
      providerCalls: 0,
    };
    const redacted = redactedReplayReport(failed);
    for (const rendered of [String(redacted), JSON.stringify(redacted)]) {
      expect(rendered).not.toContain("failure-secret");
      expect(rendered).toContain("redacted");
    }
    expect((redacted.outcome as { matchesStored: boolean }).matchesStored).toBe(true);

    const clear: ReplayReport = {
      rootId: "run",
      fnName: "workflow",
      calls: [],
      outcome: { type: "completed", value: "inner-secret", matchesStored: true },
      providerCalls: 0,
    };
    const summary = redactedReplayPendingSummary({
      fnName: "workflow",
      runs: [clear],
      counts: { completed: 1, failed: 0, diverged: 0, "new-effect": 0, frontier: 0 },
      safeToDeploy: true,
      truncated: false,
      inventoryUncertain: false,
    });
    for (const rendered of [String(summary), JSON.stringify(summary)]) {
      expect(rendered).not.toContain("inner-secret");
      expect(rendered).toContain("redacted");
    }
  });

  it("supports protected integer and fractional workflow arguments", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: config() });
    client.register("range", (_ctx, value) =>
      Array.from({ length: value as number }, (_, index) => index));
    client.register("echo", (_ctx, value) => value);
    await expect((await client.workflows.start("int", "range", [2])).result())
      .resolves.toEqual([0, 1]);
    await expect((await client.workflows.start("float", "echo", [2.5])).result())
      .resolves.toBe(2.5);
    await client.close();
  });

  it("changes a synthetic signal payload across key rotation", async () => {
    const oldProtection = new PayloadProtection({
      origins: {
        [ORIGIN]: {
          current: "k1",
          keys: { k1: { encryptionKey: key(1), fingerprintKey: key(2) } },
        },
      },
    });
    const { makeSignalBinding } = await import("../src/index.js");
    const binding = makeSignalBinding("inbox", "approval", "message");
    const oldValue = await codec(oldProtection).encodeAsync(
      { token: "secret" },
      { promiseId: "signal-context", field: "signal", signalBinding: binding },
    );
    const newValue = await codec().encodeAsync(
      { token: "secret" },
      { promiseId: "signal-context", field: "signal", signalBinding: binding },
    );
    expect(oldValue.headers?.["durable-nats:key-alias"]).toBe("k1");
    expect(newValue.headers?.["durable-nats:key-alias"]).toBe("k2");
    expect(newValue).not.toEqual(oldValue);
  });

  it("rejects invalid keyring configurations", () => {
    const valid = {
      encryptionKey: new Uint8Array(32).fill(1),
      fingerprintKey: new Uint8Array(32).fill(2),
    };
    expect(() => new PayloadProtection({
      origins: { [ORIGIN]: { current: "missing", keys: { k2: valid } } },
    })).toThrow();
    expect(() => new PayloadProtection({
      origins: {
        [ORIGIN]: {
          current: "k2",
          keys: { k2: { ...valid, encryptionKey: new Uint8Array(31) } },
        },
      },
    })).toThrow();
    expect(() => new PayloadProtection({
      origins: {
        [ORIGIN]: {
          current: "k2",
          keys: {
            k2: {
              encryptionKey: new Uint8Array(32).fill(1),
              fingerprintKey: new Uint8Array(32).fill(1),
            },
          },
        },
      },
    })).toThrow();
    expect(() => new PayloadProtection({
      origins: {
        [ORIGIN]: {
          current: "k2",
          keys: {
            k1: valid,
            k2: { ...valid, readOnly: true },
          },
        },
      },
    })).toThrow();
    expect(() => new PayloadProtection({
      origins: {
        [ORIGIN]: {
          current: "k2",
          keys: {
            k1: valid,
            k2: { encryptionKey: key(3), fingerprintKey: key(4) },
          },
        },
      },
    })).toThrow();
  });
});
