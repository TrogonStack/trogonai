import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { inspect } from "node:util";
import { describe, expect, it } from "vitest";
import {
  JsonBase64Codec,
  LocalNetwork,
  ProtectedCodec,
  ScheduleNamespace,
  canonicalDecode,
  canonicalEncode,
  makeSignalBinding,
  sealProtectedValue,
  type PayloadProtection,
} from "../src/index.js";
import {
  AuthenticationFailed,
  KeyEntry,
  KeyNotFound,
  PayloadProtection as PayloadProtectionConfig,
  UnsupportedEnvelope,
  base64UrlDecode,
  base64UrlEncode,
} from "../src/index.js";

interface VectorFile {
  testMaterial: { keys: Array<{ alias: string; encryptionKey: string; fingerprintKey: string }> };
  positive: Vector[];
  negative: Vector[];
  fingerprints: FingerprintVector[];
  invalidFingerprints: Array<{ id: string; value: string; expectedReason: string }>;
}

interface Vector {
  id: string;
  origin: string;
  promiseId?: string;
  field: "param" | "value" | "signal";
  alias: string;
  nonce?: string;
  nonceDerivation?: string;
  value?: unknown;
  wireValue?: { headers?: Record<string, string>; data: string };
  plaintextBase64?: string;
  aad?: string;
  signal?: { inbox: string; signal: string; messageId: string };
  operation?: string;
  expectedError?: string;
  expectedReason?: string;
  useKeyFromAlias?: Record<string, string>;
}

interface FingerprintVector {
  id: string;
  origin: string;
  alias: string;
  arguments: unknown;
  canonicalArgumentEncoding: string;
  expectedFingerprint: string;
}

const vectors = JSON.parse(
  readFileSync(
    fileURLToPath(new URL("../../../conformance/payload_protection/vectors.json", import.meta.url)),
    "utf8",
  ),
) as VectorFile;

function protection(
  origin = "protected-conformance",
  current = "pp-test-a",
): PayloadProtection {
  const keys: Record<string, KeyEntry> = {};
  for (const entry of vectors.testMaterial.keys) {
    keys[entry.alias] = new KeyEntry(
      base64UrlDecode(entry.encryptionKey),
      base64UrlDecode(entry.fingerprintKey),
      entry.alias !== current,
    );
  }
  return new PayloadProtectionConfig({ origins: { [origin]: { current, keys } } });
}

function codec(config: PayloadProtection = protection()): ProtectedCodec {
  return new ProtectedCodec("protected-conformance", config);
}

function binding(vector: Vector): Uint8Array | undefined {
  if (vector.signal === undefined) return undefined;
  return makeSignalBinding(
    vector.signal.inbox,
    vector.signal.signal,
    vector.signal.messageId,
  );
}

function openContext(vector: Vector): {
  promiseId: string;
  field: "param" | "value" | "signal";
  signalBinding?: Uint8Array;
} {
  const signalBinding = binding(vector);
  return {
    promiseId: vector.promiseId ?? "signal-context",
    field: vector.field,
    ...(signalBinding !== undefined ? { signalBinding } : {}),
  };
}

function expectProtectionError(
  error: unknown,
  expectedError: string | undefined,
  expectedReason: string | undefined,
): void {
  expect(error).toBeInstanceOf(Error);
  expect((error as Error).constructor.name).toBe(expectedError);
  expect((error as { reason?: string }).reason).toBe(expectedReason);
  expect(JSON.stringify(error)).not.toContain("ciphertext");
  expect(JSON.stringify(error)).not.toContain("encryptionKey");
}

describe("payload protection conformance", () => {
  const positivePromises = vectors.positive.filter((vector) => vector.field !== "signal");
  const positiveSignals = vectors.positive.filter((vector) => vector.field === "signal");
  const negativePromises = vectors.negative.filter(
    (vector) => vector.field !== "signal" && vector.operation !== "schedule.create",
  );
  const negativeSignals = vectors.negative.filter((vector) => vector.field === "signal");

  it.each(positivePromises.map((vector) => [vector.id, vector] as const))(
    "opens, seals, and decodes %s",
    async (_id, vector) => {
      const current = codec();
      const context = openContext(vector);
      const opened = current.open(vector.wireValue, context);
      expect(base64UrlEncode(opened.plaintext)).toBe(vector.plaintextBase64);
      expect(base64UrlEncode(opened.aad)).toBe(vector.aad);
      expect(canonicalDecode(opened.plaintext)).toEqual(vector.value);

      const entry = protection().origins[vector.origin]!.keys[vector.alias]!;
      const sealed = sealProtectedValue({
        plaintext: base64UrlDecode(vector.plaintextBase64!),
        origin: vector.origin,
        promiseId: vector.promiseId!,
        field: vector.field,
        alias: vector.alias,
        encryptionKey: entry.encryptionKey,
        nonce: base64UrlDecode(vector.nonce!),
        extraHeaders: vector.wireValue!.headers,
      });
      expect(sealed.value).toEqual(vector.wireValue);
      expect(base64UrlEncode(sealed.aad)).toBe(vector.aad);
      await expect(current.decodeAsync(vector.wireValue, context)).resolves.toEqual(vector.value);
    },
  );

  it.each(positiveSignals.map((vector) => [vector.id, vector] as const))(
    "opens, seals, and decodes signal %s",
    async (_id, vector) => {
      const current = codec();
      const context = openContext(vector);
      const opened = current.open(vector.wireValue, context);
      expect(base64UrlEncode(opened.plaintext)).toBe(vector.plaintextBase64);
      expect(base64UrlEncode(opened.aad)).toBe(vector.aad);
      expect(canonicalDecode(opened.plaintext)).toEqual(vector.value);
      expect(vector.nonceDerivation).toBe("synthetic-v1");

      const sealed = await current.encodeAsync(vector.value, context);
      expect(sealed).toEqual(vector.wireValue);
      await expect(current.decodeAsync(vector.wireValue, context)).resolves.toEqual(vector.value);
    },
  );

  it.each(negativePromises.map((vector) => [vector.id, vector] as const))(
    "rejects negative vector %s",
    async (_id, vector) => {
      const base = protection();
      const keys: Record<string, KeyEntry> = { ...base.origins[vector.origin]!.keys };
      for (const [alias, source] of Object.entries(vector.useKeyFromAlias ?? {})) {
        const sourceEntry = keys[source]!;
        keys[alias] = new KeyEntry(
          sourceEntry.encryptionKey,
          sourceEntry.fingerprintKey,
          keys[alias]!.readOnly,
        );
      }
      const current = codec(new PayloadProtectionConfig({
        origins: {
          [vector.origin]: { current: base.origins[vector.origin]!.current, keys },
        },
      }));
      try {
        await current.decodeAsync(vector.value, openContext(vector));
        throw new Error("expected protected read to fail");
      } catch (error) {
        expectProtectionError(error, vector.expectedError, vector.expectedReason);
      }
    },
  );

  it.each(negativeSignals.map((vector) => [vector.id, vector] as const))(
    "rejects negative signal vector %s",
    async (_id, vector) => {
      try {
        await codec().decodeAsync(vector.value, openContext(vector));
        throw new Error("expected protected read to fail");
      } catch (error) {
        expectProtectionError(error, vector.expectedError, vector.expectedReason);
      }
    },
  );

  it("refuses the protected schedule vector", async () => {
    const vector = vectors.negative.find((entry) => entry.operation === "schedule.create")!;
    const schedules = new ScheduleNamespace(new LocalNetwork(), codec());
    await expect(schedules.create({
      id: "schedule",
      cron: "* * * * *",
      promiseTimeout: 1_000,
      promiseParam: { secret: "value" },
    })).rejects.toMatchObject({
      reason: vector.expectedReason,
    });
  });

  it.each(vectors.fingerprints.map((vector) => [vector.id, vector] as const))(
    "matches fingerprint vector %s",
    (_id, vector) => {
      const current = codec();
      expect(base64UrlEncode(canonicalEncode(vector.arguments))).toBe(
        vector.canonicalArgumentEncoding,
      );
      expect(current.fingerprint(vector.arguments, vector.alias)).toBe(
        vector.expectedFingerprint,
      );
      expect(current.verifyFingerprint(vector.expectedFingerprint, vector.arguments)).toBe(true);
    },
  );

  it.each(vectors.invalidFingerprints.map((vector) => [vector.id, vector] as const))(
    "rejects invalid fingerprint %s",
    (_id, vector) => {
      expect(() => codec().verifyFingerprint(vector.value, {})).toThrowError(
        expect.objectContaining({ reason: vector.expectedReason }),
      );
    },
  );
});

describe("payload protection primitives", () => {
  it("refuses a protected Value through the clear codec", () => {
    const protectedValue = {
      headers: { "durable-nats:key-alias": "k2" },
      data: "e30",
    };
    expect(() => new JsonBase64Codec().decode(protectedValue)).toThrow(UnsupportedEnvelope);
    try {
      new JsonBase64Codec().decode(protectedValue);
    } catch (error) {
      expect((error as UnsupportedEnvelope).reason).toBe("protection_not_configured");
    }
  });

  it("validates keyrings and hides key bytes from formatting", () => {
    const key = new Uint8Array(32).fill(7);
    expect(() => new PayloadProtectionConfig({
      origins: {
        orders: {
          current: "a",
          keys: {
            a: { encryptionKey: key, fingerprintKey: key },
            b: { encryptionKey: key, fingerprintKey: key, readOnly: true },
          },
        },
      },
    })).toThrow();

    const config = protection();
    const rendered = [String(config), JSON.stringify(config), requireInspect(config)];
    for (const output of rendered) {
      expect(output).not.toContain("encryptionKey");
      expect(output).not.toContain("fingerprintKey");
      expect(output).not.toContain(vectors.testMaterial.keys[0]!.encryptionKey);
      expect(output).not.toContain(vectors.testMaterial.keys[0]!.fingerprintKey);
    }
    expect(String(config)).toContain("protected-conformance");
  });

  it("accepts base64url string keys and checks their decoded length", () => {
    const entry = vectors.testMaterial.keys[0]!;
    const fromStrings = new KeyEntry(entry.encryptionKey, entry.fingerprintKey);
    const fromBytes = new KeyEntry(
      base64UrlDecode(entry.encryptionKey),
      base64UrlDecode(entry.fingerprintKey),
    );
    const sealWith = (keyEntry: KeyEntry) => new ProtectedCodec(
      "protected-conformance",
      new PayloadProtectionConfig({
        origins: { "protected-conformance": { current: entry.alias, keys: { [entry.alias]: keyEntry } } },
      }),
    ).fingerprint(["same"]);
    expect(sealWith(fromStrings)).toBe(sealWith(fromBytes));

    const shortKey = base64UrlEncode(new Uint8Array(24).fill(9));
    expect(shortKey).toHaveLength(32);
    expect(() => new KeyEntry(entry.encryptionKey, shortKey)).toThrow(RangeError);
    expect(() => new KeyEntry(shortKey, entry.fingerprintKey)).toThrow(RangeError);
  });

  it("keeps signal nonces stable per send and varies them by message id", async () => {
    const current = codec();
    const send = (messageId: string) => current.encodeAsync(
      { token: "secret" },
      {
        promiseId: "signal-context",
        field: "signal",
        signalBinding: makeSignalBinding("inbox", "approval", messageId),
      },
    );
    const first = await send("m-1");
    const retry = await send("m-1");
    const other = await send("m-2");
    expect(first).toEqual(retry);
    expect(first.data).not.toBe(other.data);
  });

  it("uses fresh random nonces for promise Values", async () => {
    const current = codec();
    const first = await current.encodeAsync({ same: true }, { promiseId: "run", field: "value" });
    const second = await current.encodeAsync({ same: true }, { promiseId: "run", field: "value" });
    expect(first.data).not.toBe(second.data);
  });

  it("requires a signal binding for signal fields and rejects one for promises", async () => {
    const current = codec();
    await expect(current.encodeAsync(
      { secret: true },
      { promiseId: "signal-context", field: "signal" },
    )).rejects.toMatchObject({ reason: "invalid_field" });
    await expect(current.encodeAsync(
      { secret: true },
      {
        promiseId: "run",
        field: "value",
        signalBinding: makeSignalBinding("inbox", "signal", "message"),
      },
    )).rejects.toMatchObject({ reason: "invalid_field" });
  });

  it("decodes canonical integral and fractional numbers", () => {
    for (const value of [0, 2, -7, 2 ** 53 - 1, 2.5]) {
      expect(canonicalDecode(canonicalEncode(value))).toBe(value);
    }
    expect(canonicalDecode(canonicalEncode(2.0))).toBe(2);
    expect(() => canonicalEncode(2 ** 53)).toThrow();
    expect(() => canonicalEncode(Number.NaN)).toThrow();
    expect(() => canonicalEncode("\ud800")).toThrow();
  });

  it("rejects envelope versions above the safe integer bound", async () => {
    const current = new ProtectedCodec("orders", multiOriginProtection());
    const oversized = "1".repeat(5000);
    const envelope = `{"v":${oversized},"alg":"A256GCM","nonce":"","ciphertext":"","tag":""}`;
    const value = {
      headers: { "durable-nats:key-alias": "k2" },
      data: base64UrlEncode(new TextEncoder().encode(envelope)),
    };
    await expect(current.decodeAsync(value, { promiseId: "run", field: "value" }))
      .rejects.toMatchObject({ reason: "malformed_envelope" });
  });

  it("rejects origin overrides that differ from the configured origin", async () => {
    const current = new ProtectedCodec("orders", multiOriginProtection());
    const sealed = await current.encodeAsync(
      { secret: true },
      { promiseId: "run", field: "value", origin: "orders" },
    );
    await expect(current.decodeAsync(
      sealed,
      { promiseId: "run", field: "value", origin: "orders" },
    )).resolves.toEqual({ secret: true });
    await expect(current.encodeAsync(
      { secret: true },
      { promiseId: "run", field: "value", origin: "other" },
    )).rejects.toMatchObject({ reason: "invalid_value" });
    await expect(current.decodeAsync(
      sealed,
      { promiseId: "run", field: "value", origin: "other" },
    )).rejects.toMatchObject({ reason: "invalid_value" });
    expect(() => current.sealBytes(
      new Uint8Array(),
      { promiseId: "run", field: "value", nonce: new Uint8Array(12), origin: "other" },
    )).toThrow(expect.objectContaining({ reason: "invalid_value" }));
  });

  it("strips failure stacks unless configured and validates failure shape", async () => {
    const failure = {
      name: "OuterError",
      message: "outer",
      stack: "outer stack",
      cause: { name: "InnerError", message: "inner", stack: "inner stack" },
    };
    const without = new ProtectedCodec("orders", multiOriginProtection(false));
    const decodedWithout = await without.decodeAsync(
      await without.encodeFailure(failure, { promiseId: "run", field: "value" }),
      { promiseId: "run", field: "value", outcome: "rejected" },
    );
    expect(decodedWithout).toEqual({
      name: "OuterError",
      message: "outer",
      cause: { name: "InnerError", message: "inner" },
    });

    const withStacks = new ProtectedCodec("orders", multiOriginProtection(true));
    const decodedWith = await withStacks.decodeAsync(
      await withStacks.encodeFailure(failure, { promiseId: "run", field: "value" }),
      { promiseId: "run", field: "value", outcome: "rejected" },
    );
    expect(decodedWith).toEqual(failure);

    await expect(without.encodeAsync(
      "scalar",
      {
        promiseId: "run",
        field: "value",
        outcome: "rejected",
        headers: { "workflow:error": "application" },
      },
    )).rejects.toMatchObject({ reason: "invalid_plaintext" });
  });

  it("refuses to seal under a read-only alias", () => {
    const current = new ProtectedCodec("orders", multiOriginProtection());
    expect(() => current.sealBytes(
      new Uint8Array(),
      { promiseId: "run", field: "value", nonce: new Uint8Array(12), alias: "k1" },
    )).toThrow(KeyNotFound);
    const sealed = current.sealBytes(
      new Uint8Array(),
      { promiseId: "run", field: "value", nonce: new Uint8Array(12) },
    );
    expect(sealed.value.headers?.["durable-nats:key-alias"]).toBe("k2");
  });

  it("rejects error metadata on params and accepts it on rejected values", () => {
    const current = new ProtectedCodec("orders", multiOriginProtection());
    expect(() => current.sealBytes(
      new Uint8Array(),
      {
        promiseId: "run",
        field: "param",
        nonce: new Uint8Array(12),
        extraHeaders: { "workflow:error": "application" },
      },
    )).toThrow(expect.objectContaining({ reason: "forbidden_clear_metadata" }));
    const sealed = current.sealBytes(
      new Uint8Array(),
      {
        promiseId: "run",
        field: "value",
        nonce: new Uint8Array(12),
        extraHeaders: { "workflow:error": "application" },
      },
    );
    expect(sealed.value.headers?.["workflow:error"]).toBe("application");
  });

  it("fails synchronous protected codec calls instead of bypassing protection", () => {
    const current = codec();
    expect(() => current.encode({ secret: true })).toThrow(UnsupportedEnvelope);
    expect(() => current.decode({ data: "e30" })).toThrow(UnsupportedEnvelope);
  });

  it("rejects unkeyed argument digests as protected tags", () => {
    expect(() => codec().validateTags({ "workflow:args": "0".repeat(64) }))
      .toThrow(expect.objectContaining({ reason: "invalid_fingerprint" }));
  });

  it("rejects unknown workflow:error classifications", async () => {
    const current = codec();
    const value = {
      headers: {
        "durable-nats:key-alias": "pp-test-a",
        "workflow:error": "not-allowed",
      },
      data: "e30",
    };
    await expect(current.decodeAsync(value, {
      promiseId: "run",
      field: "value",
      outcome: "rejected",
    })).rejects.toMatchObject({ reason: "forbidden_clear_metadata" });
  });

  it("rejects a well-formed fingerprint with the wrong MAC", () => {
    const current = codec();
    const fingerprint = current.fingerprint({ orderId: "order-1042" });
    const prefix = fingerprint.slice(0, -1);
    const last = fingerprint.endsWith("A") ? "B" : "A";
    expect(current.verifyFingerprint(`${prefix}${last}`, { orderId: "order-1042" })).toBe(false);
  });

  it("requires the current key to be the only writable entry", () => {
    const entry = {
      encryptionKey: new Uint8Array(32).fill(1),
      fingerprintKey: new Uint8Array(32).fill(2),
    };
    expect(() => new PayloadProtectionConfig({
      origins: {
        orders: {
          current: "a",
          keys: { a: { ...entry, readOnly: true } },
        },
      },
    })).toThrow(/current/);
    expect(() => new PayloadProtectionConfig({
      origins: {
        orders: {
          current: "a",
          keys: { a: entry, b: entry },
        },
      },
    })).toThrow(/current/);
  });

  it("normalizes recursive and invalid failure extraction to typed errors", async () => {
    const current = codec();
    const cyclic: unknown[] = [];
    cyclic.push(cyclic);
    await expect(current.encodeAsync(
      cyclic,
      { promiseId: "run", field: "value", outcome: "resolved" },
    )).rejects.toMatchObject({ reason: "invalid_plaintext" });
    expect(() => current.fingerprint({ cycle: cyclic }))
      .toThrow(expect.objectContaining({ reason: "invalid_plaintext" }));

    const error = new Error("cycle");
    (error as Error & { cause?: unknown }).cause = error;
    const decoded = await current.decodeAsync(
      await current.encodeFailure(error, { promiseId: "run", field: "value" }),
      { promiseId: "run", field: "value", outcome: "rejected" },
    ) as { cause?: { name?: string; message?: string } };
    expect(decoded.cause).toEqual({ name: "Error", message: "cycle" });
  });

  it("authenticates interrupted outcomes before classifying them", async () => {
    const old = new ProtectedCodec("orders", new PayloadProtectionConfig({
      origins: {
        orders: {
          current: "k1",
          keys: { k1: { encryptionKey: new Uint8Array(32).fill(1), fingerprintKey: new Uint8Array(32).fill(2) } },
        },
      },
    }));
    const interrupted = await old.encodeFailure(
      { name: "Interrupted", message: "effect interrupted" },
      { promiseId: "run", field: "value", errorKind: "interrupted" },
    );
    const missing = new ProtectedCodec("orders", new PayloadProtectionConfig({
      origins: {
        orders: {
          current: "k2",
          keys: { k2: { encryptionKey: new Uint8Array(32).fill(3), fingerprintKey: new Uint8Array(32).fill(4) } },
        },
      },
    }));
    await expect(missing.decodeAsync(
      interrupted,
      { promiseId: "run", field: "value", outcome: "rejected" },
    )).rejects.toBeInstanceOf(KeyNotFound);
  });
});

function multiOriginProtection(failureStacks = false): PayloadProtection {
  return new PayloadProtectionConfig({
    origins: {
      orders: {
        current: "k2",
        keys: {
          k1: {
            encryptionKey: new Uint8Array(32).fill(1),
            fingerprintKey: new Uint8Array(32).fill(2),
            readOnly: true,
          },
          k2: {
            encryptionKey: new Uint8Array(32).fill(3),
            fingerprintKey: new Uint8Array(32).fill(4),
          },
        },
      },
      other: {
        current: "k2",
        keys: {
          k2: {
            encryptionKey: new Uint8Array(32).fill(5),
            fingerprintKey: new Uint8Array(32).fill(6),
          },
        },
      },
    },
    failureStacks,
  });
}

function requireInspect(value: unknown): string {
  return inspect(value);
}
