/**
 * Codec: encode/decode arbitrary values into the wire Value shape.
 *
 * Default implementation: JSON.stringify -> base64url-nopad -> value.data.
 * Protected codecs implement asynchronous encode/decode methods. Their
 * synchronous methods throw so a caller cannot bypass protection.
 */

import { randomNonce } from "./protection.js";
import {
  ERROR_HEADER,
  ERROR_KINDS,
  KEY_ALIAS_HEADER,
  PROMISE_FIELDS,
  SIGNAL_FIELD,
  canonicalDecode,
  canonicalEncode,
  deriveSignalNonce,
  fingerprintValue,
  openProtectedValue,
  parseFingerprint,
  PayloadProtection,
  redactValue,
  sealProtectedValue,
  validateTags,
  verifyFingerprint,
  type ErrorKind,
  type OpenedValue,
  type ProtectionOutcome,
  type SealedValue,
  type ValueField,
} from "./protection.js";
import {
  ARGS_TAG,
  KeyNotFound,
  PayloadTooLargeError,
  UnsupportedEnvelope,
} from "./errors.js";
import type { Value } from "./wire.js";

export interface CodecContext {
  promiseId: string;
  field: ValueField;
  origin?: string;
  outcome?: ProtectionOutcome;
  signalBinding?: Uint8Array;
  headers?: Record<string, string>;
  errorKind?: ErrorKind;
}

export interface Codec {
  readonly protected?: boolean;
  encode(value: unknown): Value;
  decode(v: Value): unknown;
  encodeAsync?(value: unknown, context?: CodecContext): Promise<Value>;
  decodeAsync?(v: Value, context?: CodecContext): Promise<unknown>;
  encodeFailure?(failure: unknown, context?: CodecContext): Promise<Value>;
  fingerprint?(argumentsValue: unknown, alias?: string): string;
  fingerprintAlias?(value: unknown): string;
  verifyFingerprint?(recorded: string, argumentsValue: unknown): boolean;
  validateTags?(tags: Record<string, string> | undefined): void;
  redact?(value: unknown, field?: ValueField): Record<string, unknown>;
  failureObject?(failure: unknown): Record<string, unknown>;
  readonly failureStacks?: boolean;
  readonly origin?: string;
  readonly currentAlias?: string;
}

export const DEFERRED_CODEC_VALUE = Symbol.for("@durable-nats/sdk/deferred-codec-value");
export const MATERIALIZED_CODEC_VALUE = Symbol.for(
  "@durable-nats/sdk/materialized-codec-value",
);

export interface DeferredCodecValue {
  value: unknown;
  field: ValueField;
  fingerprint?: boolean;
}

export interface DeferredCarrier {
  [DEFERRED_CODEC_VALUE]?: DeferredCodecValue;
  [MATERIALIZED_CODEC_VALUE]?: unknown;
}

export function deferredValue(
  value: unknown,
  field: ValueField,
  fingerprint = false,
): Value {
  const carrier: Value & DeferredCarrier = { headers: {}, data: "" };
  carrier[DEFERRED_CODEC_VALUE] = {
    value,
    field,
    ...(fingerprint ? { fingerprint: true } : {}),
  };
  return carrier;
}

export async function materializeCreateParam(
  createReq: { id: string; param?: Value; tags?: Record<string, string> },
  codec: Codec,
): Promise<void> {
  const deferred = (createReq.param as DeferredCarrier | undefined)?.[DEFERRED_CODEC_VALUE];
  if (deferred !== undefined) {
    if (!isProtectedCodec(codec)) {
      throw new Error("deferred protected value reached a clear codec");
    }
    const fingerprint = deferred.fingerprint === true
      ? codec.fingerprint(deferred.value)
      : undefined;
    createReq.param = await codec.encodeAsync(deferred.value, {
      promiseId: createReq.id,
      field: deferred.field,
    });
    if (fingerprint !== undefined) {
      createReq.tags = {
        ...(createReq.tags ?? {}),
        [ARGS_TAG]: fingerprint,
      };
    }
    (createReq as typeof createReq & DeferredCarrier)[MATERIALIZED_CODEC_VALUE] =
      deferred.value;
  }
  codec.validateTags?.(createReq.tags);
}

/**
 * Encryption plugin for JsonBase64Codec.
 * Both methods operate on the base64url-encoded string in value.data.
 */
export interface Encryptor {
  encrypt(data: string): Promise<string>;
  decrypt(data: string): Promise<string>;
}

function toBase64UrlNopad(input: string): string {
  const bytes = new TextEncoder().encode(input);
  let binary = "";
  for (const byte of bytes) {
    binary += String.fromCharCode(byte);
  }
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=/g, "");
}

function fromBase64UrlNopad(input: string): string {
  const padded = input.replace(/-/g, "+").replace(/_/g, "/");
  const remainder = padded.length % 4;
  const withPad = remainder === 0 ? padded : padded + "=".repeat(4 - remainder);
  const binary = atob(withPad);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i);
  }
  return new TextDecoder().decode(bytes);
}

/**
 * Default codec: JSON -> base64url-nopad stored in value.data.
 * This matches the durable-nats SDK's default encoding.
 *
 * Accepts an optional Encryptor. When provided, encode() returns an
 * AsyncCodec wrapper; prefer `AsyncCodec` when using encryption.
 */
export class JsonBase64Codec implements Codec {
  /** @internal */ readonly encryptor: Encryptor | undefined;
  readonly protected = false;

  constructor(opts: { encryptor?: Encryptor } = {}) {
    this.encryptor = opts.encryptor;
  }

  /** Synchronous encode (no encryptor). Throws if an encryptor is configured; use encodeAsync. */
  encode(value: unknown): Value {
    if (this.encryptor) {
      throw new Error("JsonBase64Codec: encryptor is configured; use encodeAsync() for encryption");
    }
    const json = JSON.stringify(value);
    return { data: toBase64UrlNopad(json) };
  }

  /** Asynchronous encode with optional encryption. */
  async encodeAsync(value: unknown): Promise<Value> {
    const json = JSON.stringify(value);
    const encoded = toBase64UrlNopad(json);
    if (this.encryptor) {
      const encrypted = await this.encryptor.encrypt(encoded);
      return { data: encrypted };
    }
    return { data: encoded };
  }

  decode(v: Value): unknown {
    if (this.encryptor) {
      throw new Error("JsonBase64Codec: encryptor is configured; use decodeAsync() for decryption");
    }
    if (v.headers?.[KEY_ALIAS_HEADER] !== undefined) {
      throw new UnsupportedEnvelope({
        reason: "protection_not_configured",
        field: "value",
      });
    }
    if (v.data === undefined || v.data === "") {
      return undefined;
    }
    const json = fromBase64UrlNopad(v.data);
    return JSON.parse(json) as unknown;
  }

  /** Asynchronous decode with optional decryption. */
  async decodeAsync(v: Value): Promise<unknown> {
    if (v.headers?.[KEY_ALIAS_HEADER] !== undefined) {
      throw new UnsupportedEnvelope({
        reason: "protection_not_configured",
        field: "value",
      });
    }
    if (v.data === undefined || v.data === "") {
      return undefined;
    }
    let data = v.data;
    if (this.encryptor) {
      data = await this.encryptor.decrypt(data);
    }
    const json = fromBase64UrlNopad(data);
    return JSON.parse(json) as unknown;
  }
}

function syncProtectedFailure(origin: string, field?: ValueField): UnsupportedEnvelope {
  return new UnsupportedEnvelope({
    reason: "invalid_value",
    origin,
    ...(field !== undefined ? { field } : {}),
  });
}

interface FailureObjectContext {
  alias?: string | undefined;
  field?: ValueField | undefined;
  promiseId?: string | undefined;
}

/** Codec implementing the protected payload envelope for one origin. */
export class ProtectedCodec implements Codec {
  readonly protected = true;
  readonly origin: string;
  readonly failureStacks: boolean;
  private readonly protection: PayloadProtection;
  private readonly originProtection: ReturnType<PayloadProtection["forOrigin"]>;

  constructor(
    origin: string,
    protection: PayloadProtection | import("./protection.js").PayloadProtectionOptions,
  ) {
    this.origin = origin;
    this.protection = protection instanceof PayloadProtection
      ? protection
      : new PayloadProtection(protection);
    this.originProtection = this.protection.forOrigin(origin);
    this.failureStacks = this.protection.failureStacks;
  }

  get currentAlias(): string {
    return this.originProtection.current;
  }

  encode(_value: unknown): Value {
    throw syncProtectedFailure(this.origin);
  }

  decode(_value: Value): unknown {
    throw syncProtectedFailure(this.origin);
  }

  private resolveOrigin(context?: CodecContext): string {
    if (context?.origin !== undefined && context.origin !== this.origin) {
      throw new UnsupportedEnvelope({
        reason: "invalid_value",
        origin: this.origin,
        ...(context.field !== undefined ? { field: context.field } : {}),
        ...(context.promiseId !== undefined ? { promiseId: context.promiseId } : {}),
      });
    }
    return this.origin;
  }

  private context(
    context: CodecContext | undefined,
    requireSignalBinding: boolean,
  ): { promiseId: string; field: ValueField; origin: string } {
    const origin = this.resolveOrigin(context);
    const failure = {
      origin,
      ...(context?.field !== undefined ? { field: context.field } : {}),
      ...(context?.promiseId !== undefined ? { promiseId: context.promiseId } : {}),
    };
    if (context === undefined || typeof context.promiseId !== "string" || context.promiseId === "") {
      throw new UnsupportedEnvelope({ reason: "invalid_value", ...failure });
    }
    const field = context.field;
    if (field === SIGNAL_FIELD) {
      if (context.signalBinding === undefined) {
        throw new UnsupportedEnvelope({ reason: "invalid_field", ...failure });
      }
    } else if ((PROMISE_FIELDS as readonly string[]).includes(field)) {
      if (context.signalBinding !== undefined) {
        throw new UnsupportedEnvelope({ reason: "invalid_field", ...failure });
      }
    } else {
      throw new UnsupportedEnvelope({ reason: "invalid_field", ...failure });
    }
    if (requireSignalBinding && field !== SIGNAL_FIELD && context.signalBinding !== undefined) {
      throw new UnsupportedEnvelope({ reason: "invalid_field", ...failure });
    }
    return { promiseId: context.promiseId, field, origin };
  }

  private currentKey(): { alias: string; entry: ReturnType<PayloadProtection["forOrigin"]>["keys"][string] } {
    const alias = this.originProtection.current;
    const entry = this.originProtection.keys[alias];
    if (entry === undefined || entry.readOnly) {
      throw new KeyNotFound({ reason: "key_not_found", alias, origin: this.origin });
    }
    return { alias, entry };
  }

  private writeHeaders(
    headers: Record<string, string> | undefined,
    context: { promiseId: string; field: ValueField; origin: string },
    outcome: ProtectionOutcome | undefined,
    alias: string,
  ): Record<string, string> {
    const supplied = headers ?? {};
    for (const [name, value] of Object.entries(supplied)) {
      if (typeof value !== "string") {
        throw new UnsupportedEnvelope({
          reason: "invalid_headers",
          alias,
          origin: context.origin,
          field: context.field,
          promiseId: context.promiseId,
        });
      }
      if (name === KEY_ALIAS_HEADER) {
        if (value !== alias) {
          throw new UnsupportedEnvelope({
            reason: "forbidden_clear_metadata",
            alias,
            origin: context.origin,
            field: context.field,
            promiseId: context.promiseId,
          });
        }
        continue;
      }
      if (name !== ERROR_HEADER || !(ERROR_KINDS as readonly string[]).includes(value)) {
        throw new UnsupportedEnvelope({
          reason: "forbidden_clear_metadata",
          alias,
          origin: context.origin,
          field: context.field,
          promiseId: context.promiseId,
        });
      }
      if (context.field === "param" || outcome === "resolved") {
        throw new UnsupportedEnvelope({
          reason: "forbidden_clear_metadata",
          alias,
          origin: context.origin,
          field: context.field,
          promiseId: context.promiseId,
        });
      }
    }
    if (outcome === "rejected" && supplied[ERROR_HEADER] === undefined) {
      throw new UnsupportedEnvelope({
        reason: "forbidden_clear_metadata",
        alias,
        origin: context.origin,
        field: context.field,
        promiseId: context.promiseId,
      });
    }
    return { ...supplied };
  }

  async encodeAsync(value: unknown, context?: CodecContext): Promise<Value> {
    const resolved = this.context(context, false);
    const { alias, entry } = this.currentKey();
    const extra = this.writeHeaders(context?.headers, resolved, context?.outcome, alias);
    // Protected plaintext is canonical JSON, which has no undefined; an absent
    // result seals as null, matching Client.resolve() and the other SDKs.
    const logical = value === undefined ? null : value;
    if (context?.outcome === "rejected" && !hasFailureShape(logical)) {
      throw new UnsupportedEnvelope({
        reason: "invalid_plaintext",
        alias,
        origin: resolved.origin,
        field: resolved.field,
        promiseId: resolved.promiseId,
      });
    }
    let plaintext: Uint8Array;
    try {
      plaintext = canonicalEncode(logical);
    } catch {
      throw new UnsupportedEnvelope({
        reason: "invalid_plaintext",
        alias,
        origin: resolved.origin,
        field: resolved.field,
        promiseId: resolved.promiseId,
      });
    }
    const nonce = resolved.field === SIGNAL_FIELD
      ? deriveSignalNonce({
          alias,
          origin: resolved.origin,
          signalBinding: context!.signalBinding!,
          plaintext,
          fingerprintKey: entry.fingerprintKey,
        })
      : randomNonce();
    return sealProtectedValue({
      plaintext,
      origin: resolved.origin,
      promiseId: resolved.promiseId,
      field: resolved.field,
      alias,
      encryptionKey: entry.encryptionKey,
      nonce,
      extraHeaders: extra,
      ...(context?.signalBinding !== undefined ? { signalBinding: context.signalBinding } : {}),
    }).value;
  }

  async decodeAsync(value: Value, context?: CodecContext): Promise<unknown> {
    const resolved = this.context(context, false);
    const opened = this.open(value, {
      promiseId: resolved.promiseId,
      field: resolved.field,
      origin: resolved.origin,
      ...(context?.outcome !== undefined ? { outcome: context.outcome } : {}),
      ...(context?.signalBinding !== undefined ? { signalBinding: context.signalBinding } : {}),
    });
    let decoded: unknown;
    try {
      decoded = canonicalDecode(opened.plaintext);
    } catch {
      throw new UnsupportedEnvelope({
        reason: "invalid_plaintext",
        alias: opened.alias,
        origin: resolved.origin,
        field: resolved.field,
        promiseId: resolved.promiseId,
      });
    }
    if (context?.outcome === "rejected" && !hasFailureShape(decoded)) {
      throw new UnsupportedEnvelope({
        reason: "invalid_plaintext",
        alias: opened.alias,
        origin: resolved.origin,
        field: resolved.field,
        promiseId: resolved.promiseId,
      });
    }
    return decoded;
  }

  open(
    value: unknown,
    context: {
      promiseId: string;
      field: ValueField;
      origin?: string;
      outcome?: ProtectionOutcome;
      signalBinding?: Uint8Array;
    },
  ): OpenedValue {
    const origin = this.resolveOrigin({
      promiseId: context.promiseId,
      field: context.field,
      ...(context.origin !== undefined ? { origin: context.origin } : {}),
    });
    return openProtectedValue(value, {
      origin,
      promiseId: context.promiseId,
      field: context.field,
      keyring: this.originProtection.keys,
      ...(context.outcome !== undefined ? { outcome: context.outcome } : {}),
      ...(context.signalBinding !== undefined ? { signalBinding: context.signalBinding } : {}),
    });
  }

  sealBytes(
    plaintext: Uint8Array,
    context: {
      promiseId: string;
      field: ValueField;
      nonce: Uint8Array;
      alias?: string;
      origin?: string;
      extraHeaders?: Record<string, string>;
      signalBinding?: Uint8Array;
    },
  ): SealedValue {
    const origin = this.resolveOrigin({
      promiseId: context.promiseId,
      field: context.field,
      ...(context.origin !== undefined ? { origin: context.origin } : {}),
    });
    const selected = context.alias ?? this.originProtection.current;
    if (selected !== this.originProtection.current) {
      throw new KeyNotFound({ reason: "key_not_found", alias: selected, origin });
    }
    const entry = this.originProtection.keys[selected];
    if (entry === undefined || entry.readOnly) {
      throw new KeyNotFound({ reason: "key_not_found", alias: selected, origin });
    }
    return sealProtectedValue({
      plaintext,
      origin,
      promiseId: context.promiseId,
      field: context.field,
      alias: selected,
      encryptionKey: entry.encryptionKey,
      nonce: context.nonce,
      ...(context.extraHeaders !== undefined ? { extraHeaders: context.extraHeaders } : {}),
      ...(context.signalBinding !== undefined ? { signalBinding: context.signalBinding } : {}),
    });
  }

  async encodeFailure(failure: unknown, context?: CodecContext): Promise<Value> {
    const resolved = this.context(context, false);
    const errorKind = context?.errorKind ?? "application";
    if (!(ERROR_KINDS as readonly string[]).includes(errorKind)) {
      throw new UnsupportedEnvelope({
        reason: "forbidden_clear_metadata",
        origin: resolved.origin,
        field: resolved.field,
        promiseId: resolved.promiseId,
      });
    }
    let logical: Record<string, unknown>;
    try {
      logical = this.failureObject(failure);
    } catch (error) {
      if (error instanceof UnsupportedEnvelope || error instanceof KeyNotFound) throw error;
      throw new UnsupportedEnvelope({
        reason: "invalid_plaintext",
        origin: resolved.origin,
        field: resolved.field,
        promiseId: resolved.promiseId,
      });
    }
    return this.encodeAsync(logical, {
      ...context,
      promiseId: resolved.promiseId,
      field: resolved.field,
      origin: resolved.origin,
      headers: { [ERROR_HEADER]: errorKind },
      outcome: "rejected",
    });
  }

  failureObject(failure: unknown): Record<string, unknown> {
    try {
      return normalizeFailure(failure, this.failureStacks, new WeakSet(), {});
    } catch (error) {
      if (error instanceof UnsupportedEnvelope) throw error;
      throw new UnsupportedEnvelope({
        reason: "invalid_plaintext",
        origin: this.origin,
      });
    }
  }

  fingerprint(argumentsValue: unknown, alias?: string): string {
    const selected = alias ?? this.originProtection.current;
    const entry = this.originProtection.keys[selected];
    if (entry === undefined) {
      throw new KeyNotFound({
        reason: "key_not_found",
        alias: selected,
        origin: this.origin,
      });
    }
    return fingerprintValue(argumentsValue, {
      alias: selected,
      origin: this.origin,
      fingerprintKey: entry.fingerprintKey,
    });
  }

  fingerprintAlias(value: unknown): string {
    return parseFingerprint(value, {
      origin: this.origin,
      keyring: this.originProtection.keys,
    }).alias;
  }

  verifyFingerprint(recorded: string, argumentsValue: unknown): boolean {
    return verifyFingerprint(recorded, argumentsValue, {
      origin: this.origin,
      keyring: this.originProtection.keys,
    });
  }

  validateTags(tags: Record<string, string> | undefined): void {
    validateTags(tags, {
      origin: this.origin,
      keyring: this.originProtection.keys,
    });
  }

  redact(value: unknown, field?: ValueField): Record<string, unknown> {
    return redactValue(value, field);
  }
}

function hasFailureShape(value: unknown): boolean {
  return typeof value === "object" && value !== null && !Array.isArray(value) &&
    typeof (value as Record<string, unknown>)["name"] === "string" &&
    typeof (value as Record<string, unknown>)["message"] === "string";
}

function normalizeFailure(
  failure: unknown,
  failureStacks: boolean,
  seen: WeakSet<object>,
  context: FailureObjectContext,
): Record<string, unknown> {
  if (failure instanceof PayloadTooLargeError) {
    return {
      name: failure.name,
      message: safeErrorMessage(failure),
      detail: {
        code: failure.code,
        operation: failure.operation,
        ...(failure.size !== undefined ? { size: failure.size } : {}),
        limit: failure.limit,
        kind: failure.kind,
      },
    };
  }
  if (failure instanceof Error) {
    if (seen.has(failure)) {
      return { name: safeErrorName(failure), message: safeErrorMessage(failure) };
    }
    seen.add(failure);
    const result: Record<string, unknown> = {
      name: safeErrorName(failure),
      message: safeErrorMessage(failure),
    };
    if (failureStacks) {
      const stack = failure.stack;
      if (typeof stack === "string") result["stack"] = stack;
    }
    const cause = failure.cause;
    if (cause !== undefined) {
      result["cause"] = normalizeFailureCause(cause, failureStacks, seen);
    }
    return result;
  }
  if (typeof failure === "object" && failure !== null && !Array.isArray(failure)) {
    const record = failure as Record<string, unknown>;
    const name = record["name"];
    const message = record["message"];
    if (typeof name === "string" && typeof message === "string") {
      if (seen.has(failure)) {
        return { name, message };
      }
      seen.add(failure);
      const result: Record<string, unknown> = {};
      for (const key of Object.keys(record)) {
        if (key === "name" || key === "message" || key === "cause" || key === "stack") {
          continue;
        }
        result[key] = record[key];
      }
      result["name"] = name;
      result["message"] = message;
      if (Object.prototype.hasOwnProperty.call(record, "cause")) {
        result["cause"] = normalizeFailureCause(record["cause"], failureStacks, seen);
      }
      if (failureStacks) {
        const stack = record["stack"];
        if (typeof stack === "string") result["stack"] = stack;
      }
      return result;
    }
    const result: Record<string, unknown> = {
      name: "Error",
      message: safeString(failure),
    };
    try {
      canonicalEncode(failure);
      result["detail"] = failure;
    } catch {
      // The value cannot be represented in the encrypted failure.
    }
    return result;
  }
  if (typeof failure === "string") return { name: "Error", message: failure };
  const result: Record<string, unknown> = {
    name: "Error",
    message: safeString(failure),
  };
  if (failure !== undefined) {
    try {
      canonicalEncode(failure);
      result["detail"] = failure;
    } catch {
      // The value cannot be represented in the encrypted failure.
    }
  }
  return result;
}

function normalizeFailureCause(
  cause: unknown,
  failureStacks: boolean,
  seen: WeakSet<object>,
): unknown {
  if (cause instanceof Error) return normalizeFailure(cause, failureStacks, seen, {});
  if (Array.isArray(cause)) {
    if (seen.has(cause)) return [];
    seen.add(cause);
    return cause.map((entry) => normalizeFailureCause(entry, failureStacks, seen));
  }
  if (typeof cause !== "object" || cause === null) return cause;
  if (seen.has(cause)) {
    if (hasFailureShape(cause)) {
      const record = cause as Record<string, unknown>;
      return { name: record["name"], message: record["message"] };
    }
    return {};
  }
  seen.add(cause);
  const result: Record<string, unknown> = { ...(cause as Record<string, unknown>) };
  if ("cause" in result) {
    result["cause"] = normalizeFailureCause(result["cause"], failureStacks, seen);
  }
  if (!failureStacks) delete result["stack"];
  return result;
}

function safeErrorName(error: Error): string {
  const name = error.name;
  return typeof name === "string" ? name : "Error";
}

function safeErrorMessage(error: Error): string {
  const message = error.message;
  return typeof message === "string" ? message : String(message);
}

function safeString(value: unknown): string {
  return String(value);
}

export function isProtectedCodec(codec: Codec): codec is ProtectedCodec {
  return codec.protected === true;
}

export async function encodeWithCodec(
  codec: Codec,
  value: unknown,
  context?: CodecContext,
): Promise<Value> {
  if (isProtectedCodec(codec)) {
    return codec.encodeAsync(value, context);
  }
  const encoded = codec.encode(value);
  if (context?.headers !== undefined) {
    return { ...encoded, headers: { ...(encoded.headers ?? {}), ...context.headers } };
  }
  return encoded;
}

export async function decodeWithCodec(
  codec: Codec,
  value: Value,
  context?: CodecContext,
): Promise<unknown> {
  if (isProtectedCodec(codec)) {
    return codec.decodeAsync(value, context);
  }
  return codec.decode(value);
}

export async function encodeFailureWithCodec(
  codec: Codec,
  failure: unknown,
  context: CodecContext,
  fallback: () => Value,
): Promise<Value> {
  if (isProtectedCodec(codec)) return codec.encodeFailure(failure, context);
  return fallback();
}

export const defaultCodec: Codec = new JsonBase64Codec();
