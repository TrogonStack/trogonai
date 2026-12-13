#!/usr/bin/env node

import {
  createCipheriv,
  createDecipheriv,
  createHash,
  createHmac,
} from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { TextDecoder } from "node:util";
import { isDeepStrictEqual } from "node:util";

const FORMAT = "durable-nats-payload-protection-vectors";
const FORMAT_VERSION = 1;
const ENVELOPE_VERSION = 1;
const ALGORITHM = "A256GCM";
const SIGNAL_NONCE_DERIVATION = "synthetic-v1";
const ALIAS_HEADER = "durable-nats:key-alias";
const ALIAS_PATTERN = /^[A-Za-z0-9][A-Za-z0-9._~-]{0,63}$/;
const ERROR_KINDS = new Set([
  "application",
  "interrupted",
  "invalid_input",
  "payload_too_large",
  "retry_policy_mismatch",
  "decode_failed",
  "protection_failed",
]);
const HERE = dirname(fileURLToPath(import.meta.url));
const OUTPUT = join(HERE, "vectors.json");
const UTF8 = new TextDecoder("utf-8", { fatal: true });

class ProtectionError extends Error {
  constructor(code, reason) {
    super(reason);
    this.code = code;
    this.reason = reason;
  }
}

function bytes(from, to) {
  return Array.from({ length: to - from + 1 }, (_, index) => from + index);
}

const KEY_DEFINITIONS = [
  {
    alias: "pp-test-a",
    encryptionKey: Buffer.from(bytes(0x00, 0x1f)),
    fingerprintKey: Buffer.from(bytes(0x20, 0x3f)),
  },
  {
    alias: "pp-test.b",
    encryptionKey: Buffer.from(bytes(0x40, 0x5f)),
    fingerprintKey: Buffer.from(bytes(0x60, 0x7f)),
  },
];
const KEYS = Object.fromEntries(
  KEY_DEFINITIONS.map((entry) => [entry.alias, entry]),
);

function b64(value) {
  return Buffer.from(value).toString("base64url");
}

function fromB64(value, label) {
  if (typeof value !== "string" || !/^[A-Za-z0-9_-]*$/.test(value)) {
    throw new ProtectionError("UnsupportedEnvelope", `invalid_${label}`);
  }
  const decoded = Buffer.from(value, "base64url");
  if (decoded.toString("base64url") !== value) {
    throw new ProtectionError("UnsupportedEnvelope", `invalid_${label}`);
  }
  return decoded;
}

function u32(value) {
  if (!Number.isInteger(value) || value < 0 || value > 0xffffffff) {
    throw new RangeError("u32 value out of range");
  }
  const result = Buffer.alloc(4);
  result.writeUInt32BE(value, 0);
  return result;
}

function assertValidUnicode(value) {
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index);
    if (code >= 0xd800 && code <= 0xdbff) {
      const next = value.charCodeAt(index + 1);
      if (!(next >= 0xdc00 && next <= 0xdfff)) {
        throw new TypeError("unpaired UTF-16 surrogate");
      }
      index += 1;
    } else if (code >= 0xdc00 && code <= 0xdfff) {
      throw new TypeError("unpaired UTF-16 surrogate");
    }
  }
}

function field(value) {
  if (!Buffer.isBuffer(value)) assertValidUnicode(value);
  const encoded = Buffer.isBuffer(value) ? value : Buffer.from(value, "utf8");
  return Buffer.concat([u32(encoded.length), encoded]);
}

function signalBindingFrom(signal) {
  if (
    signal === null ||
    typeof signal !== "object" ||
    typeof signal.inbox !== "string" ||
    typeof signal.signal !== "string" ||
    typeof signal.messageId !== "string"
  ) {
    throw new ProtectionError("UnsupportedEnvelope", "invalid_field");
  }
  return Buffer.concat([
    field(signal.inbox),
    field(signal.signal),
    field(signal.messageId),
  ]);
}

function makeAad({
  alias,
  version,
  algorithm,
  origin,
  promiseId,
  signal,
  field: fieldName,
}) {
  let binding;
  if (fieldName === "signal") {
    binding = field(signalBindingFrom(signal));
  } else {
    if (signal !== undefined) {
      throw new ProtectionError("UnsupportedEnvelope", "invalid_field");
    }
    binding = field(promiseId);
  }
  return Buffer.concat([
    Buffer.from("DNP1", "ascii"),
    u32(version),
    field(alias),
    field(algorithm),
    field(origin),
    binding,
    field(fieldName),
  ]);
}

function envelopeBytes(envelope) {
  return Buffer.from(
    `{"v":${envelope.v},"alg":${JSON.stringify(envelope.alg)},` +
      `"nonce":${JSON.stringify(envelope.nonce)},` +
      `"ciphertext":${JSON.stringify(envelope.ciphertext)},` +
      `"tag":${JSON.stringify(envelope.tag)}}`,
    "utf8",
  );
}

function parseEnvelope(data) {
  const raw = fromB64(data, "envelope_encoding");
  let text;
  try {
    text = UTF8.decode(raw);
  } catch {
    throw new ProtectionError("UnsupportedEnvelope", "malformed_envelope");
  }
  const match = /^\{"v":(0|[1-9][0-9]*),"alg":"([A-Za-z0-9-]+)","nonce":"([A-Za-z0-9_-]*)","ciphertext":"([A-Za-z0-9_-]*)","tag":"([A-Za-z0-9_-]*)"\}$/.exec(
    text,
  );
  if (!match) {
    throw new ProtectionError("UnsupportedEnvelope", "malformed_envelope");
  }
  const version = Number(match[1]);
  if (!Number.isSafeInteger(version)) {
    throw new ProtectionError("UnsupportedEnvelope", "malformed_envelope");
  }
  return {
    v: version,
    alg: match[2],
    nonce: match[3],
    ciphertext: match[4],
    tag: match[5],
  };
}

function validateHeaders(headers) {
  if (headers === null || typeof headers !== "object" || Array.isArray(headers)) {
    throw new ProtectionError("UnsupportedEnvelope", "invalid_headers");
  }
  for (const [name, value] of Object.entries(headers)) {
    if (typeof value !== "string") {
      throw new ProtectionError("UnsupportedEnvelope", "invalid_headers");
    }
    if (name === ALIAS_HEADER) {
      if (!ALIAS_PATTERN.test(value)) {
        throw new ProtectionError("UnsupportedEnvelope", "invalid_key_alias");
      }
      continue;
    }
    if (name === "workflow:error") {
      if (!ERROR_KINDS.has(value)) {
        throw new ProtectionError("UnsupportedEnvelope", "forbidden_clear_metadata");
      }
      continue;
    }
    throw new ProtectionError("UnsupportedEnvelope", "forbidden_clear_metadata");
  }
}

function seal(
  {
    plaintext,
    origin,
    promiseId,
    signal,
    field,
    alias,
    nonce,
    extraHeaders = {},
  },
  keys = KEYS,
) {
  if (!keys[alias]) {
    throw new ProtectionError("KeyNotFound", "key_not_found");
  }
  const aad = makeAad({
    alias,
    version: ENVELOPE_VERSION,
    algorithm: ALGORITHM,
    origin,
    promiseId,
    signal,
    field,
  });
  const cipher = createCipheriv("aes-256-gcm", keys[alias].encryptionKey, nonce, {
    authTagLength: 16,
  });
  cipher.setAAD(aad, { plaintextLength: plaintext.length });
  const ciphertext = Buffer.concat([cipher.update(plaintext), cipher.final()]);
  const envelope = {
    v: ENVELOPE_VERSION,
    alg: ALGORITHM,
    nonce: b64(nonce),
    ciphertext: b64(ciphertext),
    tag: b64(cipher.getAuthTag()),
  };
  const headers = { [ALIAS_HEADER]: alias, ...extraHeaders };
  return {
    aad,
    envelope,
    wireValue: {
      headers,
      data: b64(envelopeBytes(envelope)),
    },
  };
}

function open(value, context, keys = KEYS) {
  if (value === null || typeof value !== "object" || Array.isArray(value)) {
    throw new ProtectionError("UnsupportedEnvelope", "invalid_value");
  }
  const headers = value.headers ?? {};
  validateHeaders(headers);
  const alias = headers[ALIAS_HEADER];
  if (alias === undefined) {
    throw new ProtectionError("UnsupportedEnvelope", "missing_key_alias");
  }
  if (typeof value.data !== "string" || value.data === "") {
    throw new ProtectionError("UnsupportedEnvelope", "missing_envelope");
  }
  if (
    context.field !== "param" &&
    context.field !== "value" &&
    context.field !== "signal"
  ) {
    throw new ProtectionError("UnsupportedEnvelope", "invalid_field");
  }
  if (context.field === "signal" && context.signal === undefined) {
    throw new ProtectionError("UnsupportedEnvelope", "invalid_field");
  }
  if (context.field !== "signal" && context.signal !== undefined) {
    throw new ProtectionError("UnsupportedEnvelope", "invalid_field");
  }

  const envelope = parseEnvelope(value.data);
  if (envelope.v !== ENVELOPE_VERSION) {
    throw new ProtectionError("UnsupportedEnvelope", "unsupported_version");
  }
  if (envelope.alg !== ALGORITHM) {
    throw new ProtectionError("UnsupportedEnvelope", "unsupported_algorithm");
  }
  if (!keys[alias]) {
    throw new ProtectionError("KeyNotFound", "key_not_found");
  }

  const nonce = fromB64(envelope.nonce, "nonce");
  const ciphertext = fromB64(envelope.ciphertext, "ciphertext");
  const tag = fromB64(envelope.tag, "tag");
  if (nonce.length !== 12 || tag.length !== 16) {
    throw new ProtectionError("UnsupportedEnvelope", "invalid_envelope");
  }

  const aad = makeAad({
    alias,
    version: envelope.v,
    algorithm: envelope.alg,
    origin: context.origin,
    promiseId: context.promiseId,
    signal: context.signal,
    field: context.field,
  });
  try {
    const decipher = createDecipheriv(
      "aes-256-gcm",
      keys[alias].encryptionKey,
      nonce,
      { authTagLength: 16 },
    );
    decipher.setAAD(aad, { plaintextLength: ciphertext.length });
    decipher.setAuthTag(tag);
    const plaintext = Buffer.concat([decipher.update(ciphertext), decipher.final()]);
    return { alias, envelope, plaintext, aad };
  } catch {
    throw new ProtectionError("AuthenticationFailed", "authentication_failed");
  }
}

function readProtected(value, context, keys = KEYS) {
  const opened = open(value, context, keys);
  try {
    return { ...opened, value: canonicalDecode(opened.plaintext) };
  } catch {
    throw new ProtectionError("UnsupportedEnvelope", "invalid_plaintext");
  }
}

function nonceFor(index) {
  return Buffer.from(
    Array.from({ length: 12 }, (_, offset) => (index * 12 + offset) & 0xff),
  );
}

function deriveSignalNonce(
  { alias, origin, promiseId, signal, plaintext },
  keys = KEYS,
) {
  const aad = makeAad({
    alias,
    version: ENVELOPE_VERSION,
    algorithm: ALGORITHM,
    origin,
    promiseId,
    signal,
    field: "signal",
  });
  const message = Buffer.concat([
    Buffer.from("DNS1", "ascii"),
    u32(1),
    field(aad),
    field(plaintext),
  ]);
  return createHmac("sha256", keys[alias].fingerprintKey)
    .update(message)
    .digest()
    .subarray(0, 12);
}

function makePositive(spec, index, nonceOverride) {
  const plaintext = canonicalEncode(spec.value);
  const synthetic = nonceOverride === undefined && spec.field === "signal";
  const nonce =
    nonceOverride ??
    (synthetic
      ? deriveSignalNonce(
          {
            alias: spec.alias,
            origin: spec.origin,
            promiseId: spec.promiseId,
            signal: spec.signal,
            plaintext,
          },
          KEYS,
        )
      : nonceFor(index));
  const sealed = seal(
    {
      plaintext,
      origin: spec.origin,
      promiseId: spec.promiseId,
      signal: spec.signal,
      field: spec.field,
      alias: spec.alias,
      nonce,
      extraHeaders: spec.extraHeaders,
    },
    KEYS,
  );
  return {
    id: spec.id,
    kind: spec.kind,
    origin: spec.origin,
    ...(spec.signal
      ? { signal: spec.signal }
      : { promiseId: spec.promiseId }),
    field: spec.field,
    alias: spec.alias,
    nonce: b64(nonce),
    ...(synthetic ? { nonceDerivation: SIGNAL_NONCE_DERIVATION } : {}),
    value: spec.value,
    plaintextBase64: b64(plaintext),
    aad: b64(sealed.aad),
    envelope: sealed.envelope,
    wireValue: sealed.wireValue,
  };
}

function clone(value) {
  return JSON.parse(JSON.stringify(value));
}

function mutateEnvelope(base, mutate) {
  const envelope = parseEnvelope(base.wireValue.data);
  mutate(envelope);
  return {
    headers: clone(base.wireValue.headers),
    data: b64(envelopeBytes(envelope)),
  };
}

function makeNegative(base, spec) {
  const fieldName = spec.field ?? base.field;
  const signal =
    spec.signal ?? (fieldName === "signal" ? base.signal : undefined);
  return {
    id: spec.id,
    expectedError: spec.expectedError,
    ...(spec.expectedReason ? { expectedReason: spec.expectedReason } : {}),
    origin: spec.origin ?? base.origin,
    ...(fieldName === "signal"
      ? { signal }
      : { promiseId: spec.promiseId ?? base.promiseId }),
    field: fieldName,
    alias: spec.alias ?? base.alias,
    ...(spec.operation ? { operation: spec.operation } : {}),
    ...(spec.useKeyFromAlias ? { useKeyFromAlias: spec.useKeyFromAlias } : {}),
    value: spec.value,
  };
}

function canonicalEncode(value) {
  if (value === null) return Buffer.from([0x00]);
  if (value === false) return Buffer.from([0x01]);
  if (value === true) return Buffer.from([0x02]);
  if (typeof value === "number") {
    if (!Number.isFinite(value)) throw new TypeError("non-finite number");
    if (Number.isInteger(value) && !Number.isSafeInteger(value)) {
      throw new RangeError("unsafe integer");
    }
    const normalized = Object.is(value, -0) ? 0 : value;
    const result = Buffer.alloc(9);
    result[0] = 0x03;
    result.writeDoubleBE(normalized, 1);
    return result;
  }
  if (typeof value === "string") {
    const encoded = Buffer.from(value, "utf8");
    return Buffer.concat([Buffer.from([0x04]), field(encoded)]);
  }
  if (Array.isArray(value)) {
    return Buffer.concat([
      Buffer.from([0x05]),
      u32(value.length),
      ...value.map((entry) => canonicalEncode(entry)),
    ]);
  }
  if (typeof value === "object") {
    const entries = Object.entries(value).sort(([left], [right]) =>
      Buffer.compare(Buffer.from(left, "utf8"), Buffer.from(right, "utf8")),
    );
    const encodedEntries = [];
    for (const [key, entry] of entries) {
      encodedEntries.push(field(key), canonicalEncode(entry));
    }
    return Buffer.concat([
      Buffer.from([0x06]),
      u32(entries.length),
      ...encodedEntries,
    ]);
  }
  throw new TypeError("value is not JSON-compatible");
}

function canonicalDecode(encoded) {
  let offset = 0;

  function take(length) {
    if (!Number.isInteger(length) || length < 0 || offset + length > encoded.length) {
      throw new TypeError("truncated canonical value");
    }
    const result = encoded.subarray(offset, offset + length);
    offset += length;
    return result;
  }

  function readByte() {
    return take(1)[0];
  }

  function readLength() {
    return take(4).readUInt32BE(0);
  }

  function readString() {
    return UTF8.decode(take(readLength()));
  }

  function readValue() {
    const tag = readByte();
    if (tag === 0x00) return null;
    if (tag === 0x01) return false;
    if (tag === 0x02) return true;
    if (tag === 0x03) {
      const value = take(8).readDoubleBE(0);
      if (!Number.isFinite(value)) throw new TypeError("non-finite number");
      if (Number.isInteger(value) && !Number.isSafeInteger(value)) {
        throw new RangeError("unsafe integer");
      }
      return Object.is(value, -0) ? 0 : value;
    }
    if (tag === 0x04) return readString();
    if (tag === 0x05) {
      const count = readLength();
      return Array.from({ length: count }, () => readValue());
    }
    if (tag === 0x06) {
      const count = readLength();
      const result = {};
      let previousKey = null;
      for (let index = 0; index < count; index += 1) {
        const keyBytes = take(readLength());
        if (previousKey && Buffer.compare(previousKey, keyBytes) >= 0) {
          throw new TypeError("non-canonical object key order");
        }
        previousKey = keyBytes;
        const key = UTF8.decode(keyBytes);
        if (Object.hasOwn(result, key)) throw new TypeError("duplicate object key");
        Object.defineProperty(result, key, {
          value: readValue(),
          enumerable: true,
          configurable: true,
          writable: true,
        });
      }
      return result;
    }
    throw new TypeError("unknown canonical value tag");
  }

  const result = readValue();
  if (offset !== encoded.length) throw new TypeError("trailing canonical data");
  return result;
}

function fingerprint(alias, origin, args, keys = KEYS) {
  const canonical = canonicalEncode(args);
  const message = Buffer.concat([
    Buffer.from("DNF1", "ascii"),
    u32(1),
    field(alias),
    field(origin),
    field(canonical),
  ]);
  const mac = createHmac("sha256", keys[alias].fingerprintKey)
    .update(message)
    .digest();
  return {
    canonicalArgumentEncoding: b64(canonical),
    expectedFingerprint: `v1.${alias}.${b64(mac)}`,
  };
}

function makeFingerprint(spec, previous) {
  const result = fingerprint(spec.alias, spec.origin, spec.arguments);
  if (spec.sameFingerprintAs && previous[spec.sameFingerprintAs]) {
    const prior = previous[spec.sameFingerprintAs];
    if (
      prior.canonicalArgumentEncoding !== result.canonicalArgumentEncoding ||
      prior.expectedFingerprint !== result.expectedFingerprint
    ) {
      throw new Error(`${spec.id}: canonical fingerprint mismatch`);
    }
  }
  return {
    id: spec.id,
    origin: spec.origin,
    alias: spec.alias,
    arguments: spec.arguments,
    canonicalArgumentEncoding: result.canonicalArgumentEncoding,
    expectedFingerprint: result.expectedFingerprint,
    ...(spec.sameFingerprintAs
      ? { sameFingerprintAs: spec.sameFingerprintAs }
      : {}),
  };
}

function parseFingerprint(value) {
  if (typeof value !== "string") {
    throw new ProtectionError("UnsupportedEnvelope", "invalid_fingerprint");
  }
  if (!value.startsWith("v1.")) {
    throw new ProtectionError("UnsupportedEnvelope", "invalid_fingerprint");
  }
  const separator = value.lastIndexOf(".");
  if (separator <= 3) {
    throw new ProtectionError("UnsupportedEnvelope", "invalid_fingerprint");
  }
  const alias = value.slice(3, separator);
  if (!ALIAS_PATTERN.test(alias)) {
    throw new ProtectionError("UnsupportedEnvelope", "invalid_fingerprint");
  }
  const mac = fromB64(value.slice(separator + 1), "fingerprint");
  if (mac.length !== 32) {
    throw new ProtectionError("UnsupportedEnvelope", "invalid_fingerprint");
  }
  return { alias, mac };
}

function buildVectors() {
  const origin = "protected-conformance";
  const positiveSpecs = [
    {
      id: "result-object",
      kind: "result",
      origin,
      promiseId: "run-result",
      field: "value",
      alias: "pp-test-a",
      value: {
        orderId: "order-1042",
        ok: true,
        items: [{ sku: "tea", qty: 2 }],
        note: "leave at door",
      },
    },
    {
      id: "result-second-key",
      kind: "result",
      origin,
      promiseId: "run-second-key",
      field: "value",
      alias: "pp-test.b",
      value: { keyAlias: "pp-test.b", value: "second key" },
    },
    {
      id: "param-array",
      kind: "param",
      origin,
      promiseId: "run-param",
      field: "param",
      alias: "pp-test-a",
      value: [{ orderId: "order-1042" }, 2, true],
    },
    {
      id: "structured-failure",
      kind: "failure",
      origin,
      promiseId: "run-failure",
      field: "value",
      alias: "pp-test-a",
      extraHeaders: { "workflow:error": "application" },
      value: {
        name: "PaymentDeclined",
        message: "card ending 4242 was declined",
        cause: {
          name: "ProviderError",
          message: "issuer declined",
        },
        detail: {
          code: "do_not_honor",
          retryable: false,
        },
      },
    },
    {
      id: "empty-string",
      kind: "empty",
      origin,
      promiseId: "run-empty-string",
      field: "value",
      alias: "pp-test-a",
      value: "",
    },
    {
      id: "null-value",
      kind: "null",
      origin,
      promiseId: "run-null",
      field: "value",
      alias: "pp-test-a",
      value: null,
    },
    {
      id: "empty-object",
      kind: "empty",
      origin,
      promiseId: "run-empty-object",
      field: "value",
      alias: "pp-test-a",
      value: {},
    },
    {
      id: "empty-array",
      kind: "empty",
      origin,
      promiseId: "run-empty-array",
      field: "value",
      alias: "pp-test-a",
      value: [],
    },
    {
      id: "unicode-value",
      kind: "unicode",
      origin,
      promiseId: "run-unicode",
      field: "value",
      alias: "pp-test-a",
      value: {
        greeting: "héllo 世界",
        city: "Zürich",
        message: "καλημέρα",
      },
    },
    {
      id: "large-value",
      kind: "large",
      origin,
      promiseId: "run-large",
      field: "value",
      alias: "pp-test-a",
      value: {
        blob: "0123456789abcdef".repeat(4096),
        encoding: "repeat",
      },
    },
    {
      id: "signal-result",
      kind: "signal",
      origin,
      signal: {
        inbox: "order-inbox",
        signal: "approval",
        messageId: "m-1",
      },
      field: "signal",
      alias: "pp-test-a",
      value: {
        orderId: "order-1042",
        approved: true,
        note: "signal payload",
      },
    },
  ];

  const signalIndex = positiveSpecs.findIndex(
    (spec) => spec.id === "signal-result",
  );
  const signalSpec = positiveSpecs[signalIndex];
  const legacySignalResult = makePositive(
    signalSpec,
    signalIndex,
    nonceFor(signalIndex),
  );
  const positive = positiveSpecs.map((spec, index) => makePositive(spec, index));
  const byId = Object.fromEntries(positive.map((entry) => [entry.id, entry]));
  const result = byId["result-object"];
  const signalResult = byId["signal-result"];

  const tamperedCiphertext = mutateEnvelope(result, (envelope) => {
    const ciphertext = fromB64(envelope.ciphertext, "ciphertext");
    ciphertext[0] ^= 0x01;
    envelope.ciphertext = b64(ciphertext);
  });
  const tamperedTag = mutateEnvelope(result, (envelope) => {
    const tag = fromB64(envelope.tag, "tag");
    tag[0] ^= 0x01;
    envelope.tag = b64(tag);
  });
  const unknownVersion = mutateEnvelope(result, (envelope) => {
    envelope.v = 2;
  });
  const unknownAlgorithm = mutateEnvelope(result, (envelope) => {
    envelope.alg = "A128GCM";
  });
  const shortNonce = mutateEnvelope(result, (envelope) => {
    envelope.nonce = b64(Buffer.alloc(8, 7));
  });
  const wrongAlias = clone(result.wireValue);
  wrongAlias.headers[ALIAS_HEADER] = "pp-missing";
  const substitutedAlias = clone(result.wireValue);
  substitutedAlias.headers[ALIAS_HEADER] = "pp-test.b";
  const clearWithAlias = clone(result.wireValue);
  clearWithAlias.data = b64(
    Buffer.from(JSON.stringify({ orderId: "clear-order" }), "utf8"),
  );
  const invalidAlias = clone(result.wireValue);
  invalidAlias.headers[ALIAS_HEADER] = "bad alias";
  const nonCanonicalPlaintext = seal(
    {
      plaintext: Buffer.from([0x07]),
      origin: result.origin,
      promiseId: result.promiseId,
      field: result.field,
      alias: result.alias,
      nonce: nonceFor(20),
    },
    KEYS,
  ).wireValue;
  const nonCanonicalOuter = clone(result.wireValue);
  nonCanonicalOuter.data += "=";
  const forbiddenHeader = clone(result.wireValue);
  forbiddenHeader.headers["x-application-data"] = "application data";
  const parsedEnvelope = parseEnvelope(result.wireValue.data);
  const reorderedEnvelope = clone(result.wireValue);
  reorderedEnvelope.data = b64(
    Buffer.from(
      `{"alg":"A256GCM","v":1,"nonce":${JSON.stringify(parsedEnvelope.nonce)},` +
        `"ciphertext":${JSON.stringify(parsedEnvelope.ciphertext)},` +
        `"tag":${JSON.stringify(parsedEnvelope.tag)}}`,
      "utf8",
    ),
  );
  const duplicateEnvelope = clone(result.wireValue);
  duplicateEnvelope.data = b64(
    Buffer.from(
      `{"v":1,"v":1,"alg":"A256GCM","nonce":${JSON.stringify(parsedEnvelope.nonce)},` +
        `"ciphertext":${JSON.stringify(parsedEnvelope.ciphertext)},` +
        `"tag":${JSON.stringify(parsedEnvelope.tag)}}`,
      "utf8",
    ),
  );
  const whitespaceEnvelope = clone(result.wireValue);
  whitespaceEnvelope.data = b64(
    Buffer.from(JSON.stringify(parsedEnvelope, null, 2), "utf8"),
  );

  const negative = [
    makeNegative(result, {
      id: "wrong-alias",
      expectedError: "KeyNotFound",
      expectedReason: "key_not_found",
      alias: "pp-missing",
      value: wrongAlias,
    }),
    makeNegative(result, {
      id: "wrong-key-same-alias",
      expectedError: "AuthenticationFailed",
      expectedReason: "authentication_failed",
      useKeyFromAlias: { "pp-test-a": "pp-test.b" },
      value: result.wireValue,
    }),
    makeNegative(result, {
      id: "tampered-ciphertext",
      expectedError: "AuthenticationFailed",
      expectedReason: "authentication_failed",
      value: tamperedCiphertext,
    }),
    makeNegative(result, {
      id: "tampered-tag",
      expectedError: "AuthenticationFailed",
      expectedReason: "authentication_failed",
      value: tamperedTag,
    }),
    makeNegative(result, {
      id: "aad-promise-id-swapped",
      expectedError: "AuthenticationFailed",
      expectedReason: "authentication_failed",
      promiseId: "run-other",
      value: result.wireValue,
    }),
    makeNegative(result, {
      id: "aad-field-swapped",
      expectedError: "AuthenticationFailed",
      expectedReason: "authentication_failed",
      field: "param",
      value: result.wireValue,
    }),
    makeNegative(result, {
      id: "aad-alias-substituted",
      expectedError: "AuthenticationFailed",
      expectedReason: "authentication_failed",
      alias: "pp-test.b",
      value: substitutedAlias,
    }),
    makeNegative(result, {
      id: "unknown-envelope-version",
      expectedError: "UnsupportedEnvelope",
      expectedReason: "unsupported_version",
      value: unknownVersion,
    }),
    makeNegative(result, {
      id: "unknown-algorithm",
      expectedError: "UnsupportedEnvelope",
      expectedReason: "unsupported_algorithm",
      value: unknownAlgorithm,
    }),
    makeNegative(result, {
      id: "reordered-envelope-fields",
      expectedError: "UnsupportedEnvelope",
      expectedReason: "malformed_envelope",
      value: reorderedEnvelope,
    }),
    makeNegative(result, {
      id: "duplicate-envelope-field",
      expectedError: "UnsupportedEnvelope",
      expectedReason: "malformed_envelope",
      value: duplicateEnvelope,
    }),
    makeNegative(result, {
      id: "whitespace-envelope",
      expectedError: "UnsupportedEnvelope",
      expectedReason: "malformed_envelope",
      value: whitespaceEnvelope,
    }),
    makeNegative(result, {
      id: "invalid-nonce-length",
      expectedError: "UnsupportedEnvelope",
      expectedReason: "invalid_envelope",
      value: shortNonce,
    }),
    makeNegative(result, {
      id: "clear-value-protected-origin",
      expectedError: "UnsupportedEnvelope",
      expectedReason: "missing_key_alias",
      value: {
        data: b64(Buffer.from(JSON.stringify({ orderId: "clear-order" }), "utf8")),
      },
    }),
    makeNegative(result, {
      id: "clear-value-with-alias-protected-origin",
      expectedError: "UnsupportedEnvelope",
      expectedReason: "malformed_envelope",
      value: clearWithAlias,
    }),
    makeNegative(result, {
      id: "non-canonical-outer-encoding",
      expectedError: "UnsupportedEnvelope",
      expectedReason: "invalid_envelope_encoding",
      value: nonCanonicalOuter,
    }),
    makeNegative(result, {
      id: "forbidden-clear-header",
      expectedError: "UnsupportedEnvelope",
      expectedReason: "forbidden_clear_metadata",
      value: forbiddenHeader,
    }),
    makeNegative(result, {
      id: "invalid-key-alias",
      expectedError: "UnsupportedEnvelope",
      expectedReason: "invalid_key_alias",
      alias: "bad alias",
      value: invalidAlias,
    }),
    makeNegative(result, {
      id: "non-canonical-plaintext",
      expectedError: "UnsupportedEnvelope",
      expectedReason: "invalid_plaintext",
      value: nonCanonicalPlaintext,
    }),
    makeNegative(result, {
      id: "protected-schedule-template",
      expectedError: "UnsupportedEnvelope",
      expectedReason: "schedule_binding_unsupported",
      operation: "schedule.create",
      value: null,
    }),
    makeNegative(legacySignalResult, {
      id: "signal-message-id-swapped",
      expectedError: "AuthenticationFailed",
      expectedReason: "authentication_failed",
      signal: { ...signalResult.signal, messageId: "m-2" },
      value: legacySignalResult.wireValue,
    }),
    makeNegative(legacySignalResult, {
      id: "signal-inbox-swapped",
      expectedError: "AuthenticationFailed",
      expectedReason: "authentication_failed",
      signal: { ...signalResult.signal, inbox: "other-inbox" },
      value: legacySignalResult.wireValue,
    }),
    makeNegative(legacySignalResult, {
      id: "signal-name-swapped",
      expectedError: "AuthenticationFailed",
      expectedReason: "authentication_failed",
      signal: { ...signalResult.signal, signal: "rejection" },
      value: legacySignalResult.wireValue,
    }),
    makeNegative(legacySignalResult, {
      id: "signal-opened-as-promise-value",
      expectedError: "AuthenticationFailed",
      expectedReason: "authentication_failed",
      promiseId: "run-result",
      field: "value",
      value: legacySignalResult.wireValue,
    }),
    makeNegative(result, {
      id: "promise-value-opened-as-signal",
      expectedError: "AuthenticationFailed",
      expectedReason: "authentication_failed",
      field: "signal",
      signal: {
        inbox: "order-inbox",
        signal: "approval",
        messageId: "m-1",
      },
      value: result.wireValue,
    }),
  ];

  const fingerprintSpecs = [
    {
      id: "object-key-order",
      origin,
      alias: "pp-test-a",
      arguments: { z: "last", a: [1, true, null], nested: { b: 2, a: 1 } },
    },
    {
      id: "object-key-order-reordered",
      origin,
      alias: "pp-test-a",
      arguments: { nested: { a: 1, b: 2 }, a: [1, true, null], z: "last" },
      sameFingerprintAs: "object-key-order",
    },
    {
      id: "unicode-and-numbers",
      origin,
      alias: "pp-test-a",
      arguments: ["héllo 世界", 0, 1.5, 42, false],
    },
    {
      id: "low-entropy-value",
      origin,
      alias: "pp-test-a",
      arguments: ["1234"],
    },
    {
      id: "second-key-alias-with-dot",
      origin,
      alias: "pp-test.b",
      arguments: { orderId: "order-1042" },
    },
  ];
  const fingerprints = [];
  const fingerprintById = {};
  for (const spec of fingerprintSpecs) {
    const entry = makeFingerprint(spec, fingerprintById);
    fingerprints.push(entry);
    fingerprintById[entry.id] = entry;
  }

  const plainDigest = createHash("sha256")
    .update(JSON.stringify(["1234"]), "utf8")
    .digest("hex");
  const invalidFingerprints = [
    {
      id: "legacy-plain-sha256",
      value: plainDigest,
      expectedError: "UnsupportedEnvelope",
      expectedReason: "invalid_fingerprint",
    },
  ];

  return {
    format: FORMAT,
    formatVersion: FORMAT_VERSION,
    testMaterial: {
      warning:
        "TEST ONLY: fixed keys and nonces. Never use these values outside conformance tests.",
      keys: KEY_DEFINITIONS.map((entry) => ({
        alias: entry.alias,
        encryptionKey: b64(entry.encryptionKey),
        fingerprintKey: b64(entry.fingerprintKey),
      })),
    },
    envelope: {
      version: ENVELOPE_VERSION,
      algorithm: ALGORITHM,
      keyAliasHeader: ALIAS_HEADER,
      plaintextEncoding: "canonical-value-v1",
    },
    positive,
    negative,
    fingerprints,
    invalidFingerprints,
  };
}

function validatePositive(entry) {
  const context =
    entry.field === "signal"
      ? { origin: entry.origin, signal: entry.signal, field: entry.field }
      : {
          origin: entry.origin,
          promiseId: entry.promiseId,
          field: entry.field,
        };
  const opened = open(entry.wireValue, context, KEYS);
  const expectedPlaintext = fromB64(entry.plaintextBase64, "plaintext");
  if (!opened.plaintext.equals(expectedPlaintext)) {
    throw new Error(`${entry.id}: plaintext does not match`);
  }
  if (b64(opened.aad) !== entry.aad) {
    throw new Error(`${entry.id}: AAD does not match`);
  }
  if (!isDeepStrictEqual(opened.envelope, entry.envelope)) {
    throw new Error(`${entry.id}: envelope does not match`);
  }
  let decoded;
  try {
    decoded = canonicalDecode(expectedPlaintext);
  } catch {
    throw new Error(`${entry.id}: plaintext is not a canonical value`);
  }
  if (!isDeepStrictEqual(decoded, entry.value)) {
    throw new Error(`${entry.id}: logical value does not match`);
  }
  if (entry.field === "signal") {
    if (entry.nonceDerivation !== SIGNAL_NONCE_DERIVATION) {
      throw new Error(`${entry.id}: signal nonce derivation is not marked`);
    }
  } else if (entry.nonceDerivation !== undefined) {
    throw new Error(`${entry.id}: promise nonce must remain random`);
  }
  const extraHeaders = Object.fromEntries(
    Object.entries(entry.wireValue.headers).filter(
      ([name]) => name !== ALIAS_HEADER,
    ),
  );
  const nonce =
    entry.field === "signal"
      ? deriveSignalNonce(
          {
            alias: entry.alias,
            origin: entry.origin,
            promiseId: entry.promiseId,
            signal: entry.signal,
            plaintext: expectedPlaintext,
          },
          KEYS,
        )
      : fromB64(entry.nonce, "nonce");
  const resealed = seal(
    {
      plaintext: expectedPlaintext,
      origin: entry.origin,
      promiseId: entry.promiseId,
      signal: entry.signal,
      field: entry.field,
      alias: entry.alias,
      nonce,
      extraHeaders,
    },
    KEYS,
  );
  if (!isDeepStrictEqual(resealed.wireValue, entry.wireValue)) {
    throw new Error(`${entry.id}: resealing changed the wire value`);
  }
}

function validateSignalNonceDerivation(entry) {
  const plaintext = canonicalEncode(entry.value);
  const input = {
    alias: entry.alias,
    origin: entry.origin,
    promiseId: entry.promiseId,
    signal: entry.signal,
    plaintext,
  };
  const firstNonce = deriveSignalNonce(input);
  const retryNonce = deriveSignalNonce(input);
  if (!firstNonce.equals(retryNonce)) {
    throw new Error(`${entry.id}: identical signal retry changed its nonce`);
  }
  const first = seal(
    {
      plaintext,
      origin: entry.origin,
      promiseId: entry.promiseId,
      signal: entry.signal,
      field: "signal",
      alias: entry.alias,
      nonce: firstNonce,
    },
    KEYS,
  );
  const retry = seal(
    {
      plaintext,
      origin: entry.origin,
      promiseId: entry.promiseId,
      signal: entry.signal,
      field: "signal",
      alias: entry.alias,
      nonce: retryNonce,
    },
    KEYS,
  );
  if (!isDeepStrictEqual(first.wireValue, retry.wireValue)) {
    throw new Error(`${entry.id}: identical signal retry changed its wire value`);
  }
  const otherMessageNonce = deriveSignalNonce({
    ...input,
    signal: { ...entry.signal, messageId: "m-2" },
  });
  if (firstNonce.equals(otherMessageNonce)) {
    throw new Error(`${entry.id}: a different messageId reused the nonce`);
  }
}

function validateNegative(entry) {
  const keys = { ...KEYS };
  if (entry.useKeyFromAlias) {
    for (const [target, source] of Object.entries(entry.useKeyFromAlias)) {
      keys[target] = KEYS[source];
    }
  }
  let actual;
  try {
    if (entry.operation === "schedule.create") {
      throw new ProtectionError(
        "UnsupportedEnvelope",
        "schedule_binding_unsupported",
      );
    }
    const context =
      entry.field === "signal"
        ? { origin: entry.origin, signal: entry.signal, field: entry.field }
        : {
            origin: entry.origin,
            promiseId: entry.promiseId,
            field: entry.field,
          };
    readProtected(entry.value, context, keys);
    actual = null;
  } catch (error) {
    if (!(error instanceof ProtectionError)) throw error;
    actual = error;
  }
  if (actual === null) {
    throw new Error(`${entry.id}: expected ${entry.expectedError}, but open succeeded`);
  }
  if (actual.code !== entry.expectedError) {
    throw new Error(
      `${entry.id}: expected ${entry.expectedError}, got ${actual.code}`,
    );
  }
  if (entry.expectedReason && actual.reason !== entry.expectedReason) {
    throw new Error(
      `${entry.id}: expected reason ${entry.expectedReason}, got ${actual.reason}`,
    );
  }
}

function validateFingerprints(entries, invalidEntries) {
  const byId = {};
  for (const entry of entries) {
    const recomputed = fingerprint(entry.alias, entry.origin, entry.arguments);
    if (recomputed.canonicalArgumentEncoding !== entry.canonicalArgumentEncoding) {
      throw new Error(`${entry.id}: canonical argument encoding does not match`);
    }
    if (recomputed.expectedFingerprint !== entry.expectedFingerprint) {
      throw new Error(`${entry.id}: fingerprint does not match`);
    }
    if (entry.sameFingerprintAs) {
      const prior = byId[entry.sameFingerprintAs];
      if (prior.expectedFingerprint !== entry.expectedFingerprint) {
        throw new Error(`${entry.id}: equal arguments have different fingerprints`);
      }
    }
    byId[entry.id] = entry;
  }
  for (const entry of invalidEntries) {
    let actual;
    try {
      parseFingerprint(entry.value);
      actual = null;
    } catch (error) {
      if (!(error instanceof ProtectionError)) throw error;
      actual = error;
    }
    if (actual === null || actual.code !== entry.expectedError) {
      throw new Error(`${entry.id}: invalid fingerprint was accepted`);
    }
    if (entry.expectedReason && actual.reason !== entry.expectedReason) {
      throw new Error(`${entry.id}: invalid fingerprint reason does not match`);
    }
  }
}

function validateVectors(vectors) {
  const requiredPositive = [
    "result-object",
    "structured-failure",
    "empty-string",
    "null-value",
    "unicode-value",
    "large-value",
    "signal-result",
  ];
  for (const id of requiredPositive) {
    if (!vectors.positive.some((entry) => entry.id === id)) {
      throw new Error(`missing positive vector ${id}`);
    }
  }
  const requiredNegative = [
    "wrong-alias",
    "tampered-ciphertext",
    "tampered-tag",
    "aad-promise-id-swapped",
    "aad-field-swapped",
    "unknown-envelope-version",
    "clear-value-protected-origin",
    "invalid-key-alias",
    "non-canonical-plaintext",
    "signal-message-id-swapped",
    "signal-inbox-swapped",
    "signal-name-swapped",
    "signal-opened-as-promise-value",
    "promise-value-opened-as-signal",
  ];
  for (const id of requiredNegative) {
    if (!vectors.negative.some((entry) => entry.id === id)) {
      throw new Error(`missing negative vector ${id}`);
    }
  }
  const large = vectors.positive.find((entry) => entry.id === "large-value");
  if (fromB64(large.plaintextBase64, "plaintext").length < 65536) {
    throw new Error("large-value is smaller than 65536 bytes");
  }
  for (const entry of vectors.positive) validatePositive(entry);
  for (const entry of vectors.negative) validateNegative(entry);
  validateFingerprints(vectors.fingerprints, vectors.invalidFingerprints);
  validateSignalNonceDerivation(
    vectors.positive.find((entry) => entry.id === "signal-result"),
  );
}

function main() {
  const args = process.argv.slice(2);
  if (args.some((arg) => arg !== "--check") || args.length > 1) {
    process.stderr.write("usage: generate.mjs [--check]\n");
    process.exitCode = 1;
    return;
  }

  const vectors = buildVectors();
  const serialized = `${JSON.stringify(vectors, null, 2)}\n`;
  let valid = true;
  try {
    validateVectors(vectors);
  } catch (error) {
    valid = false;
    process.stderr.write(`vector validation failed: ${error.message}\n`);
  }

  if (args[0] === "--check") {
    let current;
    try {
      current = readFileSync(OUTPUT, "utf8");
    } catch (error) {
      valid = false;
      process.stderr.write(`cannot read vectors.json: ${error.message}\n`);
    }
    if (current !== undefined && current !== serialized) {
      valid = false;
      process.stderr.write("vectors.json is not byte-identical to the generator output\n");
    }
  } else {
    writeFileSync(OUTPUT, serialized, "utf8");
  }

  if (!valid) {
    process.exitCode = 1;
    return;
  }
  const action = args[0] === "--check" ? "verified" : "wrote";
  process.stdout.write(
    `${action} payload protection vectors: ${vectors.positive.length} positive, ` +
      `${vectors.negative.length} negative, ${vectors.fingerprints.length} fingerprint\n`,
  );
}

main();
