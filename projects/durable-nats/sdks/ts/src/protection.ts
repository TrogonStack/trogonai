/**
 * Protected payload envelopes, canonical values, and keyring configuration.
 *
 * The wire format is shared with the other durable-nats SDKs. Key material
 * is accepted as base64url text or bytes and is never included in formatting.
 */

import {
  createCipheriv,
  createDecipheriv,
  createHmac,
  randomBytes,
  timingSafeEqual,
} from "node:crypto";
import {
  AuthenticationFailed,
  KeyNotFound,
  UnsupportedEnvelope,
  isProtectionError,
} from "./errors.js";
import type { Value } from "./wire.js";

export const ENVELOPE_VERSION = 1;
export const ENVELOPE_ALGORITHM = "A256GCM";
export const KEY_ALIAS_HEADER = "durable-nats:key-alias";
export const ERROR_HEADER = "workflow:error";
export const SIGNAL_FIELD = "signal";
export const PROMISE_FIELDS = ["param", "value"] as const;

export const ERROR_KINDS = [
  "application",
  "interrupted",
  "invalid_input",
  "payload_too_large",
  "retry_policy_mismatch",
  "decode_failed",
  "protection_failed",
] as const;

export type ErrorKind = (typeof ERROR_KINDS)[number];
export type ValueField = "param" | "value" | "signal";
export type ProtectionOutcome =
  | "resolved"
  | "rejected"
  | "rejected_timedout"
  | "rejected_canceled";

export const ALLOWED_TAGS: ReadonlySet<string> = new Set([
  "workflow:target",
  "workflow:invoke",
  "workflow:fn",
  "workflow:fn-version",
  "workflow:origin",
  "workflow:parent",
  "workflow:run",
  "workflow:branch",
  "workflow:prefix",
  "workflow:schedule",
  "workflow:timer",
  "workflow:delay",
  "workflow:external",
  "workflow:scope",
  "workflow:version",
  "workflow:marker",
  "workflow:args",
  "workflow:compensation",
  "workflow:compensation-action",
  "workflow:compensation-idempotent",
  "workflow:compensation-retry",
]);

const ALIAS_PATTERN = /^[A-Za-z0-9][A-Za-z0-9._~-]{0,63}$/;
const B64URL_PATTERN = /^[A-Za-z0-9_-]*$/;
const FUNCTION_VERSION_PATTERN = /^[A-Za-z0-9_-]{1,64}$/;
const ENVELOPE_PATTERN = /^\{"v":(0|[1-9][0-9]*),"alg":"([A-Za-z0-9-]+)","nonce":"([A-Za-z0-9_-]*)","ciphertext":"([A-Za-z0-9_-]*)","tag":"([A-Za-z0-9_-]*)"\}$/;
const MAX_SAFE_INTEGER = 2 ** 53 - 1;
const U32_MAX = 0xffffffff;
const MAX_CANONICAL_DEPTH = 512;

export interface ProtectionErrorContext {
  reason: string;
  alias?: string | undefined;
  origin?: string | undefined;
  field?: string | undefined;
  promiseId?: string | undefined;
}

function invalid(
  reason: string,
  context: Omit<ProtectionErrorContext, "reason"> = {},
): UnsupportedEnvelope {
  return new UnsupportedEnvelope({ reason, ...context });
}

export function isKeyAlias(value: unknown): value is string {
  return typeof value === "string" && ALIAS_PATTERN.test(value);
}

export function base64UrlEncode(raw: Uint8Array): string {
  return Buffer.from(raw).toString("base64url");
}

export function base64UrlDecode(value: string): Uint8Array {
  return new Uint8Array(Buffer.from(value, "base64url"));
}

function strictBase64UrlDecode(
  value: string,
  reason: string,
  context: Omit<ProtectionErrorContext, "reason">,
): Uint8Array {
  if (!B64URL_PATTERN.test(value)) throw invalid(reason, context);
  try {
    const raw = Buffer.from(value, "base64url");
    if (raw.toString("base64url") !== value) throw new Error("non-canonical");
    return new Uint8Array(raw);
  } catch {
    throw invalid(reason, context);
  }
}

function u32(value: number): Buffer {
  if (!Number.isInteger(value) || value < 0 || value > U32_MAX) {
    throw new RangeError("u32 value out of range");
  }
  const out = Buffer.allocUnsafe(4);
  out.writeUInt32BE(value, 0);
  return out;
}

function field(raw: Uint8Array): Buffer {
  return Buffer.concat([u32(raw.length), Buffer.from(raw)]);
}

function utf8(value: string): Buffer {
  assertValidUnicode(value);
  return Buffer.from(value, "utf8");
}

function assertValidUnicode(value: string): void {
  for (let index = 0; index < value.length; index++) {
    const code = value.charCodeAt(index);
    if (code >= 0xd800 && code <= 0xdbff) {
      const next = value.charCodeAt(index + 1);
      if (!(next >= 0xdc00 && next <= 0xdfff)) {
        throw new TypeError("unpaired UTF-16 surrogate");
      }
      index++;
    } else if (code >= 0xdc00 && code <= 0xdfff) {
      throw new TypeError("unpaired UTF-16 surrogate");
    }
  }
}

export function makeSignalBinding(
  inbox: string,
  signal: string,
  messageId: string,
): Uint8Array {
  return new Uint8Array(Buffer.concat([
    field(utf8(inbox)),
    field(utf8(signal)),
    field(utf8(messageId)),
  ]));
}

export interface AadOptions {
  alias: string;
  version?: number;
  algorithm?: string;
  origin: string;
  promiseId?: string;
  fieldName?: ValueField;
  field?: ValueField;
  signalBinding?: Uint8Array;
}

export function makeAad(options: AadOptions): Uint8Array {
  const version = options.version ?? ENVELOPE_VERSION;
  const algorithm = options.algorithm ?? ENVELOPE_ALGORITHM;
  const fieldName = options.fieldName ?? options.field;
  if (fieldName === undefined) {
    throw new TypeError("field is required");
  }
  let binding: Buffer;
  if (fieldName === SIGNAL_FIELD) {
    if (options.signalBinding === undefined) {
      throw new TypeError("signal binding required for a signal payload");
    }
    binding = field(options.signalBinding);
  } else {
    if (options.signalBinding !== undefined) {
      throw new TypeError("signal binding requires the signal field");
    }
    if (typeof options.promiseId !== "string") {
      throw new TypeError("promiseId required for a promise Value");
    }
    binding = field(utf8(options.promiseId));
  }
  return new Uint8Array(Buffer.concat([
    Buffer.from("DNP1", "ascii"),
    u32(version),
    field(utf8(options.alias)),
    field(utf8(algorithm)),
    field(utf8(options.origin)),
    binding,
    field(Buffer.from(fieldName, "ascii")),
  ]));
}

export interface SignalNonceOptions {
  alias: string;
  origin: string;
  signalBinding: Uint8Array;
  plaintext: Uint8Array;
  fingerprintKey: Uint8Array;
  version?: number;
  algorithm?: string;
}

export function deriveSignalNonce(options: SignalNonceOptions): Uint8Array {
  const version = options.version ?? ENVELOPE_VERSION;
  const algorithm = options.algorithm ?? ENVELOPE_ALGORITHM;
  const aad = makeAad({
    alias: options.alias,
    version,
    algorithm,
    origin: options.origin,
    fieldName: SIGNAL_FIELD,
    signalBinding: options.signalBinding,
  });
  const message = Buffer.concat([
    Buffer.from("DNS1", "ascii"),
    u32(1),
    field(aad),
    field(options.plaintext),
  ]);
  return new Uint8Array(
    createHmac("sha256", options.fingerprintKey).update(message).digest().subarray(0, 12),
  );
}

function canonicalNumber(value: number): Buffer {
  if (!Number.isFinite(value)) throw new TypeError("non-finite number");
  if (Number.isInteger(value) && Math.abs(value) > MAX_SAFE_INTEGER) {
    throw new RangeError("unsafe integer");
  }
  const normalized = value === 0 ? 0 : value;
  const raw = Buffer.allocUnsafe(9);
  raw[0] = 0x03;
  raw.writeDoubleBE(normalized, 1);
  return raw;
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return false;
  const prototype = Object.getPrototypeOf(value);
  return prototype === Object.prototype || prototype === null;
}

export function canonicalEncode(value: unknown): Uint8Array {
  try {
    return new Uint8Array(encodeCanonical(value, 0));
  } catch (error) {
    if (error instanceof RangeError || error instanceof TypeError) throw error;
    throw new TypeError("value is not JSON-compatible");
  }
}

function encodeCanonical(value: unknown, depth: number): Buffer {
  if (depth > MAX_CANONICAL_DEPTH) throw new RangeError("value is too deep");
  if (value === null) return Buffer.from([0x00]);
  if (value === false) return Buffer.from([0x01]);
  if (value === true) return Buffer.from([0x02]);
  if (typeof value === "number") return canonicalNumber(value);
  if (typeof value === "string") {
    const raw = utf8(value);
    return Buffer.concat([Buffer.from([0x04]), u32(raw.length), raw]);
  }
  if (Array.isArray(value)) {
    const parts: Buffer[] = [Buffer.from([0x05]), u32(value.length)];
    for (const entry of value) parts.push(encodeCanonical(entry, depth + 1));
    return Buffer.concat(parts);
  }
  if (isPlainObject(value)) {
    const entries = Object.entries(value).map(([key, entry]) => ({ key: utf8(key), entry }));
    entries.sort((left, right) => Buffer.compare(left.key, right.key));
    for (let index = 1; index < entries.length; index++) {
      if (Buffer.compare(entries[index - 1]!.key, entries[index]!.key) === 0) {
        throw new TypeError("duplicate object key");
      }
    }
    const parts: Buffer[] = [Buffer.from([0x06]), u32(entries.length)];
    for (const entry of entries) {
      parts.push(u32(entry.key.length), entry.key, encodeCanonical(entry.entry, depth + 1));
    }
    return Buffer.concat(parts);
  }
  throw new TypeError("value is not JSON-compatible");
}

class CanonicalReader {
  private offset = 0;
  private readonly raw: Uint8Array;

  constructor(raw: Uint8Array) {
    this.raw = raw;
  }

  private take(length: number): Buffer {
    if (!Number.isSafeInteger(length) || length < 0 || this.offset + length > this.raw.length) {
      throw new RangeError("truncated canonical value");
    }
    const result = Buffer.from(this.raw.subarray(this.offset, this.offset + length));
    this.offset += length;
    return result;
  }

  private byte(): number {
    return this.take(1)[0]!;
  }

  private length(): number {
    return this.take(4).readUInt32BE(0);
  }

  private string(): string {
    const raw = this.take(this.length());
    try {
      return new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(raw);
    } catch {
      throw new TypeError("invalid UTF-8");
    }
  }

  value(depth = 0): unknown {
    if (depth > MAX_CANONICAL_DEPTH) throw new RangeError("value is too deep");
    const tag = this.byte();
    if (tag === 0x00) return null;
    if (tag === 0x01) return false;
    if (tag === 0x02) return true;
    if (tag === 0x03) {
      const raw = this.take(8);
      const value = raw.readDoubleBE(0);
      if (!Number.isFinite(value)) throw new TypeError("non-finite number");
      if (value === 0 && (raw[0]! & 0x80) !== 0) {
        throw new TypeError("non-canonical negative zero");
      }
      if (Number.isInteger(value) && Math.abs(value) > MAX_SAFE_INTEGER) {
        throw new RangeError("unsafe integer");
      }
      return value;
    }
    if (tag === 0x04) return this.string();
    if (tag === 0x05) {
      const count = this.length();
      const result: unknown[] = [];
      for (let index = 0; index < count; index++) result.push(this.value(depth + 1));
      return result;
    }
    if (tag === 0x06) {
      const count = this.length();
      const result: Record<string, unknown> = {};
      let previous: Buffer | undefined;
      for (let index = 0; index < count; index++) {
        const keyRaw = this.take(this.length());
        if (previous !== undefined && Buffer.compare(previous, keyRaw) >= 0) {
          throw new TypeError("non-canonical object key order");
        }
        previous = keyRaw;
        let key: string;
        try {
          key = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(keyRaw);
        } catch {
          throw new TypeError("invalid UTF-8");
        }
        if (Object.prototype.hasOwnProperty.call(result, key)) {
          throw new TypeError("duplicate object key");
        }
        Object.defineProperty(result, key, {
          value: this.value(depth + 1),
          enumerable: true,
          configurable: true,
          writable: true,
        });
      }
      return result;
    }
    throw new TypeError("unknown canonical value tag");
  }

  finish(): void {
    if (this.offset !== this.raw.length) throw new RangeError("trailing canonical data");
  }
}

export function canonicalDecode(raw: Uint8Array): unknown {
  const reader = new CanonicalReader(raw);
  const value = reader.value();
  reader.finish();
  return value;
}

export type KeyMaterial = string | Uint8Array;

export interface KeyEntryOptions {
  encryptionKey: KeyMaterial;
  fingerprintKey: KeyMaterial;
  readOnly?: boolean;
}

function decodeKey(value: KeyMaterial, label: string): Uint8Array {
  if (typeof value === "string") {
    if (!B64URL_PATTERN.test(value)) {
      throw new TypeError(`${label} must be base64url without padding`);
    }
    const decoded = Buffer.from(value, "base64url");
    if (decoded.toString("base64url") !== value) {
      throw new TypeError(`${label} must be base64url without padding`);
    }
    return new Uint8Array(decoded);
  }
  if (value instanceof Uint8Array) return new Uint8Array(value);
  throw new TypeError(`${label} must be bytes or base64url text`);
}

function keyEntryInspect(entry: KeyEntry): string {
  return `KeyEntry { readOnly: ${entry.readOnly} }`;
}

/** One keyring entry. Secret bytes are hidden from JSON and inspection. */
export class KeyEntry {
  readonly #encryptionKey: Uint8Array;
  readonly #fingerprintKey: Uint8Array;
  readonly readOnly: boolean;

  constructor(options: KeyEntryOptions);
  constructor(encryptionKey: KeyMaterial, fingerprintKey: KeyMaterial, readOnly?: boolean);
  constructor(
    encryptionKeyOrOptions: KeyMaterial | KeyEntryOptions,
    fingerprintKey?: KeyMaterial,
    readOnly = false,
  ) {
    const options = typeof encryptionKeyOrOptions === "object" &&
        !(encryptionKeyOrOptions instanceof Uint8Array)
      ? encryptionKeyOrOptions
      : undefined;
    const encryptionKey = options !== undefined
      ? options.encryptionKey
      : encryptionKeyOrOptions as KeyMaterial;
    const fingerprint = options !== undefined
      ? options.fingerprintKey
      : fingerprintKey;
    const readOnlyValue = options !== undefined ? options.readOnly ?? false : readOnly;
    if (fingerprint === undefined) {
      throw new TypeError("fingerprintKey is required");
    }
    const encryption = decodeKey(encryptionKey, "encryptionKey");
    const fingerprintBytes = decodeKey(fingerprint, "fingerprintKey");
    if (encryption.length !== 32 || fingerprintBytes.length !== 32) {
      throw new RangeError("protection keys must be exactly 32 bytes");
    }
    if (timingSafeEqual(encryption, fingerprintBytes)) {
      throw new TypeError("encryption and fingerprint keys must differ");
    }
    if (typeof readOnlyValue !== "boolean") {
      throw new TypeError("readOnly must be a boolean");
    }
    this.#encryptionKey = encryption;
    this.#fingerprintKey = fingerprintBytes;
    this.readOnly = readOnlyValue;
    Object.freeze(this);
  }

  get encryptionKey(): Uint8Array {
    return new Uint8Array(this.#encryptionKey);
  }

  get fingerprintKey(): Uint8Array {
    return new Uint8Array(this.#fingerprintKey);
  }

  toJSON(): Record<string, unknown> {
    return { readOnly: this.readOnly };
  }

  toString(): string {
    return keyEntryInspect(this);
  }

  [Symbol.for("nodejs.util.inspect.custom")](): string {
    return keyEntryInspect(this);
  }
}

export type KeyEntryInput = KeyEntry | KeyEntryOptions;

export interface OriginProtectionOptions {
  current: string;
  keys: Record<string, KeyEntryInput>;
}

/** Validated keyring for one origin. */
export class OriginProtection {
  readonly current: string;
  readonly keys: Readonly<Record<string, KeyEntry>>;

  constructor(options: OriginProtectionOptions);
  constructor(current: string, keys: Record<string, KeyEntryInput>);
  constructor(
    currentOrOptions: string | OriginProtectionOptions,
    keys?: Record<string, KeyEntryInput>,
  ) {
    const current = typeof currentOrOptions === "string"
      ? currentOrOptions
      : currentOrOptions.current;
    const keyEntries = typeof currentOrOptions === "string"
      ? keys
      : currentOrOptions.keys;
    if (keyEntries === undefined) throw new TypeError("origin protection requires keys");
    if (!isKeyAlias(current)) throw new TypeError("current key alias is invalid");
    if (!isPlainObject(keyEntries) || Object.keys(keyEntries).length === 0) {
      throw new TypeError("origin protection requires keys");
    }
    const normalized: Record<string, KeyEntry> = Object.create(null) as Record<string, KeyEntry>;
    for (const [alias, value] of Object.entries(keyEntries)) {
      if (!isKeyAlias(alias)) throw new TypeError("key alias is invalid");
      normalized[alias] = value instanceof KeyEntry
        ? value
        : new KeyEntry(value.encryptionKey, value.fingerprintKey, value.readOnly ?? false);
    }
    if (normalized[current] === undefined) {
      throw new TypeError("current key alias is missing from the keyring");
    }
    const writable = Object.entries(normalized)
      .filter(([, entry]) => !entry.readOnly)
      .map(([alias]) => alias);
    if (writable.length !== 1 || writable[0] !== current || normalized[current]!.readOnly) {
      throw new TypeError("exactly one current writable key is required");
    }
    this.current = current;
    this.keys = Object.freeze(normalized);
    Object.freeze(this);
  }

  toJSON(): Record<string, unknown> {
    return {
      current: this.current,
      aliases: Object.keys(this.keys).sort(),
    };
  }

  toString(): string {
    return `OriginProtection { current: ${this.current}, aliases: [${Object.keys(this.keys).sort().join(", ")}] }`;
  }

  [Symbol.for("nodejs.util.inspect.custom")](): string {
    return this.toString();
  }
}

export interface PayloadProtectionOptions {
  origins: Record<string, OriginProtection | OriginProtectionOptions>;
  failureStacks?: boolean;
}

export class PayloadProtection {
  readonly origins: Readonly<Record<string, OriginProtection>>;
  readonly failureStacks: boolean;

  constructor(options: PayloadProtectionOptions | Record<string, OriginProtection | OriginProtectionOptions>) {
    const raw = (options as PayloadProtectionOptions).origins !== undefined
      ? options as PayloadProtectionOptions
      : { origins: options as Record<string, OriginProtection | OriginProtectionOptions> };
    if (!isPlainObject(raw.origins) || Object.keys(raw.origins).length === 0) {
      throw new TypeError("payload protection requires at least one origin");
    }
    if (raw.failureStacks !== undefined && typeof raw.failureStacks !== "boolean") {
      throw new TypeError("failureStacks must be a boolean");
    }
    const origins: Record<string, OriginProtection> = Object.create(null) as Record<string, OriginProtection>;
    for (const [origin, value] of Object.entries(raw.origins)) {
      if (origin.length === 0) throw new TypeError("origin must be a non-empty string");
      origins[origin] = value instanceof OriginProtection
        ? value
        : new OriginProtection(value.current, value.keys);
    }
    this.origins = Object.freeze(origins);
    this.failureStacks = raw.failureStacks ?? false;
    Object.freeze(this);
  }

  static from(
    value: PayloadProtection | PayloadProtectionOptions | Record<string, OriginProtection | OriginProtectionOptions>,
  ): PayloadProtection {
    return value instanceof PayloadProtection ? value : new PayloadProtection(value);
  }

  forOrigin(origin: string): OriginProtection {
    const protection = this.origins[origin];
    if (protection === undefined) {
      throw new TypeError("payload protection is not configured for the origin");
    }
    return protection;
  }

  toJSON(): Record<string, unknown> {
    return {
      origins: Object.fromEntries(
        Object.entries(this.origins).map(([origin, protection]) => [origin, protection.toJSON()]),
      ),
      failureStacks: this.failureStacks,
    };
  }

  toString(): string {
    return `PayloadProtection { origins: [${Object.keys(this.origins).sort().join(", ")}], failureStacks: ${this.failureStacks} }`;
  }

  [Symbol.for("nodejs.util.inspect.custom")](): string {
    return this.toString();
  }
}

export interface Envelope {
  v: number;
  alg: string;
  nonce: string;
  ciphertext: string;
  tag: string;
}

function envelopeBytes(envelope: Envelope): Buffer {
  return Buffer.from(
    `{"v":${envelope.v},"alg":${JSON.stringify(envelope.alg)},"nonce":${JSON.stringify(envelope.nonce)},"ciphertext":${JSON.stringify(envelope.ciphertext)},"tag":${JSON.stringify(envelope.tag)}}`,
    "utf8",
  );
}

function parseEnvelope(
  data: string,
  context: Omit<ProtectionErrorContext, "reason">,
): Envelope {
  const raw = strictBase64UrlDecode(data, "invalid_envelope_encoding", context);
  let text: string;
  try {
    text = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(raw);
  } catch {
    throw invalid("malformed_envelope", context);
  }
  const match = ENVELOPE_PATTERN.exec(text);
  if (match === null) throw invalid("malformed_envelope", context);
  const rawVersion = match[1]!;
  if (rawVersion.length > String(MAX_SAFE_INTEGER).length) {
    throw invalid("malformed_envelope", context);
  }
  const version = Number(rawVersion);
  if (!Number.isSafeInteger(version) || version > MAX_SAFE_INTEGER) {
    throw invalid("malformed_envelope", context);
  }
  return {
    v: version,
    alg: match[2]!,
    nonce: match[3]!,
    ciphertext: match[4]!,
    tag: match[5]!,
  };
}

function validatedHeaders(
  value: unknown,
  context: { origin: string; field?: string; promiseId?: string },
): { headers: Record<string, string>; alias?: string; errorKind?: string } {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw invalid("invalid_value", context);
  }
  const raw = value as Record<string, unknown>;
  const rawHeaders = raw["headers"];
  const headers: Record<string, string> = Object.create(null) as Record<string, string>;
  if (rawHeaders !== undefined) {
    if (typeof rawHeaders !== "object" || rawHeaders === null || Array.isArray(rawHeaders)) {
      throw invalid("invalid_headers", context);
    }
    for (const [name, item] of Object.entries(rawHeaders)) {
      if (typeof item !== "string") throw invalid("invalid_headers", context);
      headers[name] = item;
    }
  }
  const alias = headers[KEY_ALIAS_HEADER];
  if (alias !== undefined && !isKeyAlias(alias)) {
    throw invalid("invalid_key_alias", context);
  }
  let errorKind: string | undefined;
  for (const [name, item] of Object.entries(headers)) {
    if (name === KEY_ALIAS_HEADER) continue;
    if (name !== ERROR_HEADER || !(ERROR_KINDS as readonly string[]).includes(item)) {
      throw invalid("forbidden_clear_metadata", { ...context, alias });
    }
    errorKind = item;
  }
  return {
    headers,
    ...(alias !== undefined ? { alias } : {}),
    ...(errorKind !== undefined ? { errorKind } : {}),
  };
}

export interface OpenProtectedValueOptions {
  origin: string;
  promiseId: string;
  field: ValueField;
  keyring: Readonly<Record<string, KeyEntry>>;
  outcome?: ProtectionOutcome;
  signalBinding?: Uint8Array;
}

export interface OpenedValue {
  alias: string;
  envelope: Envelope;
  plaintext: Uint8Array;
  aad: Uint8Array;
}

export function openProtectedValue(
  value: unknown,
  options: OpenProtectedValueOptions,
): OpenedValue {
  const context = {
    origin: options.origin,
    field: options.field,
    promiseId: options.promiseId,
  };
  const { alias, errorKind } = validatedHeaders(value, context);
  if (alias === undefined) throw invalid("missing_key_alias", context);
  const raw = value as Record<string, unknown>;
  if (typeof raw["data"] !== "string" || raw["data"] === "") {
    throw invalid("missing_envelope", { ...context, alias });
  }
  if (options.field === SIGNAL_FIELD) {
    if (options.signalBinding === undefined) {
      throw invalid("invalid_field", { ...context, alias });
    }
  } else if ((PROMISE_FIELDS as readonly string[]).includes(options.field)) {
    if (options.signalBinding !== undefined) {
      throw invalid("invalid_field", { ...context, alias });
    }
  } else {
    throw invalid("invalid_field", { ...context, alias });
  }
  if (options.field === "param" && errorKind !== undefined) {
    throw invalid("forbidden_clear_metadata", { ...context, alias });
  }
  if (options.outcome === "resolved" && errorKind !== undefined) {
    throw invalid("forbidden_clear_metadata", { ...context, alias });
  }
  if (options.outcome === "rejected" && errorKind === undefined) {
    throw invalid("forbidden_clear_metadata", { ...context, alias });
  }
  const withAlias = { ...context, alias };
  const envelope = parseEnvelope(raw["data"] as string, withAlias);
  if (envelope.v !== ENVELOPE_VERSION) {
    throw invalid("unsupported_version", withAlias);
  }
  if (envelope.alg !== ENVELOPE_ALGORITHM) {
    throw invalid("unsupported_algorithm", withAlias);
  }
  const entry = options.keyring[alias];
  if (entry === undefined) throw new KeyNotFound({ reason: "key_not_found", ...withAlias });
  const nonce = strictBase64UrlDecode(envelope.nonce, "invalid_nonce", withAlias);
  const ciphertext = strictBase64UrlDecode(envelope.ciphertext, "invalid_ciphertext", withAlias);
  const tag = strictBase64UrlDecode(envelope.tag, "invalid_tag", withAlias);
  if (nonce.length !== 12 || tag.length !== 16) {
    throw invalid("invalid_envelope", withAlias);
  }
  const aad = makeAad({
    alias,
    version: envelope.v,
    algorithm: envelope.alg,
    origin: options.origin,
    promiseId: options.promiseId,
    fieldName: options.field,
    ...(options.signalBinding !== undefined ? { signalBinding: options.signalBinding } : {}),
  });
  try {
    const decipher = createDecipheriv("aes-256-gcm", entry.encryptionKey, nonce, {
      authTagLength: 16,
    });
    decipher.setAAD(Buffer.from(aad), { plaintextLength: ciphertext.length });
    decipher.setAuthTag(Buffer.from(tag));
    const plaintext = Buffer.concat([
      decipher.update(Buffer.from(ciphertext)),
      decipher.final(),
    ]);
    return {
      alias,
      envelope,
      plaintext: new Uint8Array(plaintext),
      aad,
    };
  } catch (error) {
    if (isProtectionError(error)) throw error;
    throw new AuthenticationFailed({
      reason: "authentication_failed",
      ...withAlias,
    });
  }
}

export interface SealProtectedValueOptions {
  plaintext: Uint8Array;
  origin: string;
  promiseId: string;
  field: ValueField;
  alias: string;
  encryptionKey: Uint8Array;
  nonce: Uint8Array;
  extraHeaders?: Record<string, string>;
  signalBinding?: Uint8Array;
}

export interface SealedValue {
  value: Value;
  envelope: Envelope;
  aad: Uint8Array;
}

export function sealProtectedValue(options: SealProtectedValueOptions): SealedValue {
  const context = {
    origin: options.origin,
    field: options.field,
    promiseId: options.promiseId,
  };
  if (!isKeyAlias(options.alias)) {
    throw invalid("invalid_key_alias", context);
  }
  if (options.field === SIGNAL_FIELD) {
    if (options.signalBinding === undefined) {
      throw invalid("invalid_field", { ...context, alias: options.alias });
    }
  } else if ((PROMISE_FIELDS as readonly string[]).includes(options.field)) {
    if (options.signalBinding !== undefined) {
      throw invalid("invalid_field", { ...context, alias: options.alias });
    }
  } else {
    throw invalid("invalid_field", { ...context, alias: options.alias });
  }
  if (options.nonce.length !== 12) {
    throw invalid("invalid_envelope", { ...context, alias: options.alias });
  }
  const aad = makeAad({
    alias: options.alias,
    version: ENVELOPE_VERSION,
    algorithm: ENVELOPE_ALGORITHM,
    origin: options.origin,
    promiseId: options.promiseId,
    fieldName: options.field,
    ...(options.signalBinding !== undefined ? { signalBinding: options.signalBinding } : {}),
  });
  const headers: Record<string, string> = { [KEY_ALIAS_HEADER]: options.alias };
  if (options.extraHeaders !== undefined) {
    for (const [name, item] of Object.entries(options.extraHeaders)) {
      if (name === KEY_ALIAS_HEADER) {
        if (item !== options.alias) {
          throw invalid("forbidden_clear_metadata", { ...context, alias: options.alias });
        }
        continue;
      }
      if (name !== ERROR_HEADER || !(ERROR_KINDS as readonly string[]).includes(item)) {
        throw invalid("forbidden_clear_metadata", { ...context, alias: options.alias });
      }
      if (options.field === "param") {
        throw invalid("forbidden_clear_metadata", { ...context, alias: options.alias });
      }
      headers[name] = item;
    }
  }
  const cipher = createCipheriv("aes-256-gcm", options.encryptionKey, options.nonce, {
    authTagLength: 16,
  });
  cipher.setAAD(Buffer.from(aad), { plaintextLength: options.plaintext.length });
  const ciphertext = Buffer.concat([
    cipher.update(Buffer.from(options.plaintext)),
    cipher.final(),
  ]);
  const tag = cipher.getAuthTag();
  const envelope: Envelope = {
    v: ENVELOPE_VERSION,
    alg: ENVELOPE_ALGORITHM,
    nonce: base64UrlEncode(options.nonce),
    ciphertext: base64UrlEncode(ciphertext),
    tag: base64UrlEncode(tag),
  };
  return {
    value: {
      headers,
      data: base64UrlEncode(envelopeBytes(envelope)),
    },
    envelope,
    aad,
  };
}

export interface FingerprintOptions {
  alias: string;
  origin: string;
  fingerprintKey: Uint8Array;
}

export function fingerprintValue(
  argumentsValue: unknown,
  options: FingerprintOptions,
): string {
  let canonical: Uint8Array;
  try {
    canonical = canonicalEncode(argumentsValue);
  } catch {
    throw invalid("invalid_plaintext", {
      alias: options.alias,
      origin: options.origin,
    });
  }
  const message = Buffer.concat([
    Buffer.from("DNF1", "ascii"),
    u32(1),
    field(utf8(options.alias)),
    field(utf8(options.origin)),
    field(canonical),
  ]);
  const mac = createHmac("sha256", options.fingerprintKey).update(message).digest();
  return `v1.${options.alias}.${base64UrlEncode(mac)}`;
}

export function parseFingerprint(
  value: unknown,
  options: { origin: string; keyring: Readonly<Record<string, KeyEntry>> },
): { alias: string; mac: Uint8Array } {
  const parsed = parseFingerprintParts(value, options.origin);
  if (options.keyring[parsed.alias] === undefined) {
    throw new KeyNotFound({
      reason: "key_not_found",
      alias: parsed.alias,
      origin: options.origin,
    });
  }
  return parsed;
}

function parseFingerprintParts(
  value: unknown,
  origin: string,
): { alias: string; mac: Uint8Array } {
  const fail = (): UnsupportedEnvelope => invalid("invalid_fingerprint", {
    origin,
  });
  if (typeof value !== "string" || !value.startsWith("v1.")) throw fail();
  const separator = value.lastIndexOf(".");
  if (separator <= 3) throw fail();
  const alias = value.slice(3, separator);
  if (!isKeyAlias(alias)) throw fail();
  const mac = strictBase64UrlDecode(value.slice(separator + 1), "invalid_fingerprint", {
    origin,
  });
  if (mac.length !== 32) throw fail();
  return { alias, mac };
}

export function verifyFingerprint(
  value: unknown,
  argumentsValue: unknown,
  options: { origin: string; keyring: Readonly<Record<string, KeyEntry>> },
): boolean {
  const parsed = parseFingerprint(value, options);
  const entry = options.keyring[parsed.alias]!;
  const actual = fingerprintValue(argumentsValue, {
    alias: parsed.alias,
    origin: options.origin,
    fingerprintKey: entry.fingerprintKey,
  });
  const actualMac = parseFingerprint(actual, options).mac;
  return timingSafeEqual(Buffer.from(parsed.mac), Buffer.from(actualMac));
}

function validTagValue(name: string, value: string): boolean {
  if ([
    "workflow:invoke",
    "workflow:fn",
    "workflow:origin",
    "workflow:parent",
    "workflow:run",
    "workflow:branch",
    "workflow:prefix",
    "workflow:schedule",
    "workflow:version",
  ].includes(name)) {
    return value.length > 0 && !Array.from(value).some((char) => (char.codePointAt(0) ?? 0) < 0x20);
  }
  if (name === "workflow:target") {
    if (value.length === 0 || /[@?#]/.test(value)) return false;
    return !Array.from(value).some((char) => (char.codePointAt(0) ?? 0) < 0x20);
  }
  if (name === "workflow:fn-version") return FUNCTION_VERSION_PATTERN.test(value);
  if (name === "workflow:timer" || name === "workflow:external") return value === "true";
  if (name === "workflow:delay") {
    if (!/^\d+$/.test(value)) return false;
    const parsed = Number(value);
    return Number.isSafeInteger(parsed) && parsed >= 0;
  }
  if (name === "workflow:scope") return value === "local" || value === "global";
  if (name === "workflow:marker") return value === "inflight";
  if (name === "workflow:compensation") return value === "true";
  if (name === "workflow:compensation-action") {
    const bytes = utf8TagLength(value);
    return bytes >= 1 && bytes <= 256 && !hasControlCharacter(value);
  }
  if (name === "workflow:compensation-idempotent") {
    return value === "true" || value === "false";
  }
  if (name === "workflow:compensation-retry") {
    return validCompensationRetry(value);
  }
  return false;
}

function utf8TagLength(value: string): number {
  try {
    return utf8(value).length;
  } catch {
    return -1;
  }
}

function hasControlCharacter(value: string): boolean {
  for (const char of value) {
    const code = char.codePointAt(0) ?? 0;
    if (code < 0x20 || (code >= 0x7f && code <= 0x9f)) return true;
  }
  return false;
}

function validCompensationRetry(value: string): boolean {
  const bytes = utf8TagLength(value);
  if (bytes < 0 || bytes > 256) return false;
  let parsed: unknown;
  try {
    parsed = JSON.parse(value);
  } catch {
    return false;
  }
  if (!isPlainObject(parsed)) return false;
  const expected = [
    "baseDelayMs",
    "jitter",
    "maxAttempts",
    "maxDelayMs",
    "multiplier",
  ];
  const keys = Object.keys(parsed).sort();
  if (keys.length !== expected.length) return false;
  for (let index = 0; index < expected.length; index++) {
    if (keys[index] !== expected[index]) return false;
  }
  const maxAttempts = parsed["maxAttempts"];
  const validMaxAttempts = maxAttempts === "infinity" ||
    (typeof maxAttempts === "number" &&
      Number.isSafeInteger(maxAttempts) &&
      maxAttempts >= 1);
  if (!validMaxAttempts) return false;
  const validDelay = (delay: unknown): boolean =>
    typeof delay === "number" &&
    Number.isSafeInteger(delay) &&
    delay >= 0 &&
    delay <= MAX_SAFE_INTEGER;
  if (!validDelay(parsed["baseDelayMs"]) || !validDelay(parsed["maxDelayMs"])) {
    return false;
  }
  const multiplier = parsed["multiplier"];
  if (
    typeof multiplier !== "number" ||
    !Number.isFinite(multiplier) ||
    multiplier < 1
  ) {
    return false;
  }
  return typeof parsed["jitter"] === "boolean";
}

export function validateTags(
  tags: Record<string, string> | undefined,
  options: { origin: string; keyring: Readonly<Record<string, KeyEntry>> },
): void {
  if (tags === undefined) return;
  if (typeof tags !== "object" || tags === null || Array.isArray(tags)) {
    throw invalid("forbidden_clear_metadata", { origin: options.origin });
  }
  for (const [name, value] of Object.entries(tags)) {
    if (typeof value !== "string" || !ALLOWED_TAGS.has(name)) {
      throw invalid("forbidden_clear_metadata", { origin: options.origin });
    }
    if (name === "workflow:args") {
      parseFingerprint(value, options);
      continue;
    }
    if (!validTagValue(name, value)) {
      throw invalid("forbidden_clear_metadata", { origin: options.origin });
    }
  }
}

export function isEmptyValue(value: Value | undefined): boolean {
  if (value === undefined) return false;
  const headers = value.headers;
  const hasHeaders = headers !== undefined && Object.keys(headers).length > 0;
  return !hasHeaders && (value.data === undefined || value.data === "");
}

export function isLifecycleSettlement(
  state: string,
  value: Value | undefined,
): boolean {
  return (state === "rejected_timedout" || state === "rejected_canceled") && isEmptyValue(value);
}

const PROTOCOL_EMPTY_PARAM_FUNCTIONS = new Set([
  "durable-nats:race",
  "durable-nats:now",
  "durable-nats:random",
  "durable-nats:uuid",
  "durable-nats:flush",
]);

/** Protocol records that carry no application param may use an empty Value. */
export function protocolAllowsEmptyParam(
  state: string,
  tags: Record<string, string>,
): boolean {
  if (tags["workflow:version"] !== undefined) return state === "pending";
  return tags["workflow:timer"] === "true" ||
    tags["workflow:external"] === "true" ||
    tags["workflow:marker"] === "inflight" ||
    PROTOCOL_EMPTY_PARAM_FUNCTIONS.has(tags["workflow:fn"] ?? "");
}

/** Protocol records that carry no application result may use an empty Value. */
export function protocolAllowsEmptyValue(
  state: string,
  tags: Record<string, string>,
): boolean {
  if (state === "pending") return true;
  if (state === "resolved" && tags["workflow:timer"] === "true") return true;
  return state === "resolved" && tags["workflow:marker"] === "inflight";
}

export function redactValue(
  value: unknown,
  field?: ValueField,
): Record<string, unknown> {
  const generic = { redacted: true, reason: "protected" };
  try {
    if (typeof value !== "object" || value === null || Array.isArray(value)) return generic;
    const raw = value as Record<string, unknown>;
    const headers = raw["headers"];
    const data = raw["data"];
    if (typeof headers !== "object" || headers === null || Array.isArray(headers)) return generic;
    const alias = (headers as Record<string, unknown>)[KEY_ALIAS_HEADER];
    if (!isKeyAlias(alias) || typeof data !== "string") return generic;
    const envelope = parseEnvelope(data, {
      alias,
      origin: "",
      ...(field !== undefined ? { field } : {}),
      promiseId: "",
    });
    if (envelope.v !== 1 || envelope.alg !== "A256GCM") return generic;
    return {
      redacted: true,
      keyAlias: alias,
      envelopeVersion: envelope.v,
      algorithm: envelope.alg,
      field: field ?? null,
      encodedBytes: data.length,
    };
  } catch {
    return generic;
  }
}

export interface RestoreKey {
  alias: string;
  purposes: string[];
  envelopeVersions: number[];
  algorithms: string[];
}

export type RestoreEntry =
  | {
      field: ValueField;
      value: unknown;
      tags?: Record<string, string> | null | undefined;
    }
  | readonly [ValueField, unknown, (Record<string, string> | null | undefined)?];

export function restoreReceipt(
  origin: string,
  entries: Iterable<RestoreEntry>,
  tags?: Iterable<Record<string, string> | undefined> | Record<string, string>,
): Record<string, unknown> {
  const aliases = new Map<string, {
    versions: Set<number>;
    algorithms: Set<string>;
    purposes: Set<string>;
  }>();
  const fields = new Set<string>();
  const tagSets: Array<Record<string, string> | undefined> = [];
  if (tags !== undefined && tags !== null) {
    if (isPlainObject(tags)) {
      tagSets.push(tags as Record<string, string>);
    } else {
      for (const tagSet of tags) tagSets.push(tagSet);
    }
  }
  for (const entry of entries) {
    const tuple = entry as readonly [
      ValueField,
      unknown,
      (Record<string, string> | undefined)?,
    ];
    const record = entry as {
      field: ValueField;
      value: unknown;
      tags?: Record<string, string> | undefined;
    };
    const fieldName = Array.isArray(entry) ? tuple[0] : record.field;
    const value = Array.isArray(entry) ? tuple[1] : record.value;
    const entryTags = Array.isArray(entry) ? tuple[2] : record.tags;
    if (entryTags !== undefined && entryTags !== null) tagSets.push(entryTags);
    if (fieldName !== "param" && fieldName !== "value") {
      throw invalid("invalid_field", { origin, field: fieldName });
    }
    let headers: unknown;
    let data: unknown;
    if (typeof value === "object" && value !== null && !Array.isArray(value)) {
      headers = (value as Record<string, unknown>)["headers"];
      data = (value as Record<string, unknown>)["data"];
    }
    const alias = typeof headers === "object" && headers !== null && !Array.isArray(headers)
      ? (headers as Record<string, unknown>)[KEY_ALIAS_HEADER]
      : undefined;
    if (!isKeyAlias(alias) || typeof data !== "string") {
      throw invalid("missing_key_alias", { origin, field: fieldName });
    }
    const envelope = parseEnvelope(data, { alias, origin, field: fieldName, promiseId: "" });
    const bucket = aliases.get(alias) ?? {
      versions: new Set<number>(),
      algorithms: new Set<string>(),
      purposes: new Set<string>(),
    };
    bucket.versions.add(envelope.v);
    bucket.algorithms.add(envelope.alg);
    bucket.purposes.add("decrypt");
    bucket.purposes.add("fingerprint");
    aliases.set(alias, bucket);
    fields.add(fieldName);
  }
  for (const tagSet of tagSets) {
    if (tagSet === undefined || tagSet === null) continue;
    if (!isPlainObject(tagSet)) {
      throw invalid("forbidden_clear_metadata", { origin });
    }
    const fingerprint = tagSet["workflow:args"];
    if (fingerprint === undefined) continue;
    const parsed = parseFingerprintParts(fingerprint, origin);
    const bucket = aliases.get(parsed.alias) ?? {
      versions: new Set<number>(),
      algorithms: new Set<string>(),
      purposes: new Set<string>(),
    };
    bucket.purposes.add("fingerprint");
    aliases.set(parsed.alias, bucket);
  }
  const requiredKeys: RestoreKey[] = [...aliases.entries()]
    .sort(([left], [right]) => left < right ? -1 : left > right ? 1 : 0)
    .map(([alias, bucket]) => ({
      alias,
      purposes: [...bucket.purposes].sort(),
      envelopeVersions: [...bucket.versions].sort((a, b) => a - b),
      algorithms: [...bucket.algorithms].sort(),
    }));
  return {
    format: "durable-nats-protection-restore/v1",
    origin,
    requiredKeys,
    fields: [...fields].sort(),
    oldKeysReadOnly: true,
  };
}

export function randomNonce(): Uint8Array {
  return new Uint8Array(randomBytes(12));
}

export function protectedFailureMessage(failure: unknown): string {
  if (typeof failure === "object" && failure !== null && !Array.isArray(failure)) {
    const name = (failure as Record<string, unknown>)["name"];
    const message = (failure as Record<string, unknown>)["message"];
    if (typeof name === "string" && typeof message === "string") {
      return `${name}: ${message}`;
    }
  }
  return "protected failure";
}
