/**
 * Errors and identity helpers for the replay contract
 * (see docs/replay-semantics.md).
 */

import { createHash } from "node:crypto";
import type { Codec } from "./codec.js";
import type { EngineInfo, Tags, Value } from "./wire.js";
import type {
  CancellationNotice,
  CancellationRecord,
} from "./cancellation.js";
import type { CompensationRecord } from "./compensation.js";

export const ARGS_TAG = "workflow:args";

export interface ProtectionFailureContext {
  reason: string;
  alias?: string | undefined;
  origin?: string | undefined;
  field?: string | undefined;
  promiseId?: string | undefined;
}

/** Base class for typed, redacted payload-protection failures. */
export class ProtectionError extends Error {
  readonly reason: string;
  readonly alias: string | undefined;
  readonly origin: string | undefined;
  readonly field: string | undefined;
  readonly promiseId: string | undefined;

  constructor(context: ProtectionFailureContext) {
    super(context.reason);
    this.name = new.target.name;
    this.reason = context.reason;
    this.alias = context.alias;
    this.origin = context.origin;
    this.field = context.field;
    this.promiseId = context.promiseId;
  }

  toJSON(): Record<string, unknown> {
    return {
      name: this.name,
      reason: this.reason,
      ...(this.alias !== undefined ? { alias: this.alias } : {}),
      ...(this.origin !== undefined ? { origin: this.origin } : {}),
      ...(this.field !== undefined ? { field: this.field } : {}),
      ...(this.promiseId !== undefined ? { promiseId: this.promiseId } : {}),
    };
  }
}

/** The envelope or fingerprint names an alias absent from the keyring. */
export class KeyNotFound extends ProtectionError {}

/** AES-GCM authentication failed for a retained Value. */
export class AuthenticationFailed extends ProtectionError {}

/** A Value is missing, malformed, unsupported, or outside the clear allowlist. */
export class UnsupportedEnvelope extends ProtectionError {}

export function isProtectionError(error: unknown): error is ProtectionError {
  return error instanceof ProtectionError;
}

function sortKeys(_key: string, value: unknown): unknown {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return value;
  const sorted: Record<string, unknown> = {};
  for (const key of Object.keys(value).sort()) sorted[key] = (value as Record<string, unknown>)[key];
  return sorted;
}

/** Compact JSON with object keys sorted recursively. */
export function canonicalJson(value: unknown): string {
  return JSON.stringify(value, sortKeys);
}

/**
 * Lowercase hex SHA-256 of the compact JSON of the arguments with object keys
 * sorted recursively, computed before encoding or encryption. Undefined when
 * the arguments cannot be serialized.
 */
export function digestArgs(args: readonly unknown[]): string | undefined {
  try {
    return createHash("sha256").update(canonicalJson(args), "utf8").digest("hex");
  } catch {
    return undefined;
  }
}

export type CallIdentity =
  | { readonly kind: "function"; readonly name: string }
  | { readonly kind: "timer" }
  | { readonly kind: "returned" }
  | { readonly kind: "unknown" };

const TIMER: CallIdentity = { kind: "timer" };
const UNKNOWN: CallIdentity = { kind: "unknown" };
export const RETURNED: CallIdentity = { kind: "returned" };

/**
 * Reads the identity of the call that created a promise from its tags. Steps,
 * rpcs and detached calls identify by function name, sleeps by the timer tag.
 */
export function identityOf(tags: Tags | undefined): CallIdentity {
  if (tags?.["workflow:timer"] === "true") return TIMER;
  const name = tags?.["workflow:fn"] ?? tags?.["workflow:invoke"] ?? tags?.["workflow:target"];
  return name ? { kind: "function", name } : UNKNOWN;
}

export function describeIdentity(identity: CallIdentity): string {
  switch (identity.kind) {
    case "function":
      return `function "${identity.name}"`;
    case "timer":
      return "sleep timer";
    case "returned":
      return "function return";
    case "unknown":
      return "unknown call";
  }
}

/** Identities with no recorded call (legacy promises) never conflict. */
export function identitiesConflict(expected: CallIdentity, found: CallIdentity): boolean {
  if (expected.kind === "unknown" || found.kind === "unknown") return false;
  if (expected.kind !== found.kind) return true;
  return expected.kind === "function" && found.kind === "function" && expected.name !== found.name;
}

/**
 * How a replay diverged. `identity` is a call to a different function or timer,
 * `args` the same function with different arguments (digests are lowercase hex
 * SHA-256 of the canonical JSON arguments), `unconsumed` a function that returned with
 * stored children left past the last position it claimed.
 */
export type Mismatch =
  | { readonly kind: "identity" }
  | { readonly kind: "args"; readonly expected: string; readonly found: string }
  | { readonly kind: "unconsumed" };

/**
 * Raised when a replayed call does not match the child stored under the same
 * ID, or when the function returned with stored children left unconsumed. The
 * worker releases the task instead of settling the promise.
 */
export class NondeterminismError extends Error {
  readonly childId: string;
  readonly expected: CallIdentity;
  readonly found: CallIdentity;
  readonly mismatch: Mismatch;

  constructor(childId: string, expected: CallIdentity, found: CallIdentity, mismatch: Mismatch = { kind: "identity" }) {
    super(describeMismatch(childId, expected, found, mismatch));
    this.name = "NondeterminismError";
    this.childId = childId;
    this.expected = expected;
    this.found = found;
    this.mismatch = mismatch;
  }
}

function describeMismatch(childId: string, expected: CallIdentity, found: CallIdentity, mismatch: Mismatch): string {
  switch (mismatch.kind) {
    case "identity":
      return (
        `nondeterminism at ${childId}: stored child is ${describeIdentity(expected)}, ` +
        `code made ${describeIdentity(found)}`
      );
    case "args":
      return (
        `nondeterminism at ${childId}: arguments of ${describeIdentity(expected)} changed ` +
        `(stored digest ${mismatch.expected}, code digest ${mismatch.found})`
      );
    case "unconsumed":
      return (
        `nondeterminism at ${childId}: stored child is ${describeIdentity(expected)}, ` +
        `but the function returned without making that call`
      );
  }
}

/**
 * A server problem while reading or writing journal state. Not a failure of
 * the function: the worker releases the task without consuming retries.
 */
export class TransientError extends Error {
  readonly subject: string;

  constructor(message: string, subject: string, cause: unknown) {
    super(message, { cause });
    this.name = "TransientError";
    this.subject = subject;
  }
}

export class JournalLoadError extends TransientError {
  constructor(childId: string, cause: unknown) {
    super(`journal load failed at ${childId}`, childId, cause);
    this.name = "JournalLoadError";
  }
}

/**
 * A server, network or timeout failure while a task ran a call. The function
 * never sees it, so it cannot swallow it, and the worker releases the task
 * without consuming retries.
 */
export class InfrastructureError extends TransientError {
  constructor(promiseId: string, cause: unknown) {
    super(`a call failed on the server or the network in ${promiseId}`, promiseId, cause);
    this.name = "InfrastructureError";
  }
}

export class InflightMarkerError extends TransientError {
  constructor(markerId: string, cause: unknown) {
    super(`in-flight marker ${markerId} could not be read or written`, markerId, cause);
    this.name = "InflightMarkerError";
  }
}

export class VersionMarkerError extends TransientError {
  readonly markerId: string;

  constructor(markerId: string, cause: unknown) {
    super(`version marker ${markerId} could not be read or written`, markerId, cause);
    this.name = "VersionMarkerError";
    this.markerId = markerId;
  }
}

export class TaskCreateError extends TransientError {
  constructor(childId: string, cause: unknown) {
    super(`task for ${childId} could not be created`, childId, cause);
    this.name = "TaskCreateError";
  }
}

export class ValueDecodeError extends Error {
  constructor(readonly promiseId: string, readonly field: "param" | "value", cause: unknown) {
    super(`stored ${field} of ${promiseId} could not be decoded`, { cause });
    this.name = "ValueDecodeError";
  }
}

export interface DecodeStoredValueOptions {
  origin?: string;
  outcome?: "resolved" | "rejected" | "rejected_timedout" | "rejected_canceled";
  signalBinding?: Uint8Array;
}

/**
 * Async decode for an application read path. Protection failures stay typed
 * so the worker can park instead of converting them into decode failures.
 */
export async function decodeStoredValueAsync(
  codec: Codec,
  value: Value,
  promiseId: string,
  field: "param" | "value",
  options: DecodeStoredValueOptions = {},
): Promise<unknown> {
  try {
    if (codec.protected === true) {
      if (codec.decodeAsync === undefined) {
        throw new UnsupportedEnvelope({
          reason: "invalid_value",
          ...(codec.origin !== undefined ? { origin: codec.origin } : {}),
          field,
          promiseId,
        });
      }
      return await codec.decodeAsync(value, {
        promiseId,
        field,
        ...(options.origin !== undefined ? { origin: options.origin } : {}),
        ...(options.outcome !== undefined ? { outcome: options.outcome } : {}),
        ...(options.signalBinding !== undefined ? { signalBinding: options.signalBinding } : {}),
      });
    }
    return codec.decode(value);
  } catch (cause) {
    if (isProtectionError(cause)) throw cause;
    throw new ValueDecodeError(promiseId, field, cause);
  }
}

/** An authenticated application rejection. The message never carries stack data. */
export class ProtectedFailureError extends Error {
  readonly reason: Record<string, unknown>;
  readonly errorKind: string | undefined;

  constructor(failure: Record<string, unknown>, errorKind?: string) {
    const name = typeof failure["name"] === "string" ? failure["name"] : "Error";
    const message = typeof failure["message"] === "string" ? failure["message"] : "";
    super(`${name}: ${message}`);
    this.name = "ProtectedFailureError";
    this.reason = failure;
    this.errorKind = errorKind;
  }
}

export function isProtectedFailure(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value) &&
    typeof (value as Record<string, unknown>)["name"] === "string" &&
    typeof (value as Record<string, unknown>)["message"] === "string";
}

export function payloadTooLargeFromProtectedFailure(
  value: unknown,
  errorKind: string | undefined,
): PayloadTooLargeError | undefined {
  if (errorKind !== "payload_too_large" || !isProtectedFailure(value)) return undefined;
  const detail = value["detail"];
  if (typeof detail !== "object" || detail === null || Array.isArray(detail)) return undefined;
  const record = detail as Record<string, unknown>;
  if (record["kind"] !== "transport" && record["kind"] !== "state") return undefined;
  if (typeof record["limit"] !== "number" || !Number.isSafeInteger(record["limit"])) {
    return undefined;
  }
  const size = record["size"];
  if (size !== undefined && (typeof size !== "number" || !Number.isSafeInteger(size))) {
    return undefined;
  }
  const operation = typeof record["operation"] === "string" ? record["operation"] : "task.fulfill";
  return new PayloadTooLargeError({
    operation,
    size: size as number | undefined,
    limit: record["limit"],
    kind: record["kind"],
  });
}

export function decodeStoredValue(codec: Codec, value: Value, promiseId: string, field: "param" | "value"): unknown {
  try {
    return codec.decode(value);
  } catch (cause) {
    throw new ValueDecodeError(promiseId, field, cause);
  }
}

export function decodeFailureValue(error: ValueDecodeError): Value {
  return {
    headers: {
      "workflow:error": "decode_failed",
      "workflow:decode_field": error.field,
      "workflow:decode_promise_sha256": createHash("sha256").update(error.promiseId, "utf8").digest("hex"),
      error: JSON.stringify({ message: "stored workflow data could not be decoded" }),
    },
  };
}

/** Errors that release the task instead of settling or retrying it. */
export function isReleasable(err: unknown): err is NondeterminismError | TransientError {
  return err instanceof NondeterminismError || err instanceof TransientError;
}

export function isNotFound(err: unknown): boolean {
  if (isUnrecognizedReply(err)) return false;
  const e = err as { status?: number; response?: { head?: { status?: number } } };
  return e?.status === 404 || e?.response?.head?.status === 404;
}

export function statusOf(err: unknown): number | undefined {
  if (isUnrecognizedReply(err)) return undefined;
  const e = err as { status?: number; response?: { head?: { status?: number } } };
  return e?.status ?? e?.response?.head?.status;
}

/**
 * Thrown by a Network when a request never got an answer from the server: a
 * connection failure, a timeout or a closed subscription.
 */
export class NetworkError extends Error {
  constructor(message: string, cause?: unknown) {
    super(message, { cause });
    this.name = "NetworkError";
  }
}

export type PayloadLimitKind = "transport" | "state";

export interface PayloadTooLargeOptions {
  /** The wire operation whose encoded request or resulting state was too large. */
  operation: string;
  /** Observed encoded request or serialized state size, when known. */
  size?: number | undefined;
  /** The transport or state limit in bytes. */
  limit: number;
  /** Which limit refused the value. */
  kind: PayloadLimitKind;
}

/**
 * A request or resulting state exceeded a transport or engine state limit.
 * This is a correctable request failure, not a retryable infrastructure error.
 */
export class PayloadTooLargeError extends Error {
  readonly code = "payload_too_large";
  readonly retryable = false;
  readonly operation: string;
  readonly size: number | undefined;
  readonly limit: number;
  readonly kind: PayloadLimitKind;
  /** Engine status for state refusals; transport preflight failures have none. */
  readonly status: number | undefined;

  constructor(options: PayloadTooLargeOptions) {
    const size = options.size === undefined ? "an unknown number of" : String(options.size);
    const subject = options.kind === "state" ? "resulting state" : "encoded request";
    const limitDescription = options.kind === "state" ? "payload limit" : "transport payload limit";
    super(
      `${options.operation}: ${subject} of ${size} bytes exceeds the ` +
        `${options.limit} byte ${limitDescription}; ` +
        "store the value externally and pass a reference, size and digest",
    );
    this.name = "PayloadTooLargeError";
    this.operation = options.operation;
    this.size = options.size;
    this.limit = options.limit;
    this.kind = options.kind;
    this.status = options.kind === "state" ? 400 : undefined;
  }
}

export interface ParsedStatePayloadLimit {
  readonly size: number;
  readonly limit: number;
}

const STATE_PAYLOAD_LIMIT =
  /^resulting state of (0|[1-9]\d*) bytes exceeds the (0|[1-9]\d*) byte payload limit$/;
const HTTP_BODY_LIMIT = /^request body size exceeds limit (0|[1-9]\d*)$/;

function byteCount(text: string): number | undefined {
  if (text.trim() === "") return undefined;
  const value = Number(text);
  if (!Number.isSafeInteger(value)) return undefined;
  if (value < 0) return undefined;
  return value;
}

/** Parses the engine's state-budget refusal without retaining any other text. */
export function parseStatePayloadLimit(message: unknown): ParsedStatePayloadLimit | undefined {
  if (typeof message !== "string") return undefined;
  const match = STATE_PAYLOAD_LIMIT.exec(message);
  if (match === null) return undefined;
  const size = byteCount(match[1]!);
  if (size === undefined) return undefined;
  const limit = byteCount(match[2]!);
  if (limit === undefined) return undefined;
  return { size, limit };
}

/** Parses the HTTP library's body-limit refusal. */
export function parseHttpBodyLimit(message: unknown): number | undefined {
  if (typeof message !== "string") return undefined;
  const match = HTTP_BODY_LIMIT.exec(message);
  return match === null ? undefined : byteCount(match[1]!);
}

/**
 * The caller-side result wait reached its end-to-end deadline. The durable run
 * is not settled, cancelled, released, or retried.
 */
export class ResultWaitTimeoutError extends Error {
  readonly promiseId: string;
  readonly timeoutMs: number;
  readonly firstError: unknown;

  constructor(promiseId: string, timeoutMs: number, firstError?: unknown) {
    super(
      `Handle.result(): timed out polling promise "${promiseId}" after ${timeoutMs} ms`,
      firstError === undefined ? undefined : { cause: firstError },
    );
    this.name = "ResultWaitTimeoutError";
    this.promiseId = promiseId;
    this.timeoutMs = timeoutMs;
    this.firstError = firstError;
  }
}

/** Engine statuses this SDK revision understands. */
export const KNOWN_ERROR_STATUSES: ReadonlySet<number> = new Set([
  0, 400, 401, 403, 404, 408, 409, 410, 422, 429, 500, 501, 503,
]);

export type UnrecognizedReplyReason =
  | "status"
  | "code"
  | "kind"
  | "operation"
  | "malformed_body";

export interface UnrecognizedReplyOptions {
  transport: "nats" | "http";
  reason: UnrecognizedReplyReason;
  status?: number | undefined;
  /** The operation the SDK requested. */
  kind?: string | undefined;
  /** The operation named by the reply, when it differs. */
  replyKind?: string | undefined;
  code?: string | undefined;
  data?: unknown;
  cause?: unknown;
}

/**
 * A reply outside the engine contract this SDK revision recognizes.
 *
 * The mutation outcome is ambiguous. The worker must leave the task for
 * reconciliation instead of retrying it, settling it, or running user code
 * again. It is deliberately not an infrastructure error.
 */
export class UnrecognizedReplyError extends NetworkError {
  readonly transport: "nats" | "http";
  readonly reason: UnrecognizedReplyReason;
  readonly status: number | undefined;
  readonly kind: string | undefined;
  readonly replyKind: string | undefined;
  readonly code: string | undefined;
  readonly data: unknown;

  constructor(options: UnrecognizedReplyOptions) {
    const transport = options.transport === "nats" ? "NATS" : "HTTP";
    const details = [
      options.status !== undefined ? `status ${options.status}` : undefined,
      options.replyKind !== undefined && options.replyKind !== ""
        ? `kind ${options.replyKind}`
        : undefined,
      options.code !== undefined ? `code ${options.code}` : undefined,
      options.reason,
    ].filter((part): part is string => part !== undefined);
    super(
      `unrecognized ${transport} reply for ${options.kind ?? "request"}: ${details.join(", ")}`,
      options.cause === undefined ? undefined : { cause: options.cause },
    );
    this.name = "UnrecognizedReplyError";
    this.transport = options.transport;
    this.reason = options.reason;
    this.status = options.status;
    this.kind = options.kind;
    this.replyKind = options.replyKind;
    this.code = options.code;
    this.data = options.data;
  }
}

export function isUnrecognizedReply(err: unknown): err is UnrecognizedReplyError {
  return err instanceof UnrecognizedReplyError;
}

/** Base class for an unsuccessful engine capability negotiation. */
export class EngineDiscoveryError extends Error {
  constructor(message: string, options?: ErrorOptions) {
    super(message, options);
    this.name = new.target.name;
  }
}

export interface EngineIncompatibleOptions {
  missingCapabilities?: Iterable<string>;
  engineInfo?: EngineInfo | undefined;
  status?: number | undefined;
  cause?: unknown;
}

/**
 * The responding engine cannot satisfy the requested capability contract.
 *
 * A successful discovery response that lacks required capabilities carries
 * the missing names and the responding engine's metadata. An engine without
 * discovery support carries the status that established the incompatibility.
 */
export class EngineIncompatibleError extends EngineDiscoveryError {
  readonly missingCapabilities: readonly string[];
  readonly engineInfo: EngineInfo | undefined;
  readonly status: number | undefined;

  constructor(message: string, options: EngineIncompatibleOptions = {}) {
    super(message, { cause: options.cause });
    this.name = "EngineIncompatibleError";
    this.missingCapabilities = Object.freeze([
      ...new Set(options.missingCapabilities ?? []),
    ]);
    this.engineInfo = options.engineInfo;
    this.status = options.status;
  }
}

export interface EngineUnavailableOptions {
  reason?: unknown;
  status?: number | undefined;
}

/** The engine did not answer discovery; a later attempt may succeed. */
export class EngineUnavailableError extends EngineDiscoveryError {
  readonly reason: unknown;
  readonly status: number | undefined;

  constructor(message: string, options: EngineUnavailableOptions = {}) {
    super(message, { cause: options.reason });
    this.name = "EngineUnavailableError";
    this.reason = options.reason;
    this.status = options.status;
  }
}

/** Whether a failed request came from the server or the network rather than a rejection of the request. */
export function isInfrastructureError(err: unknown): boolean {
  if (err instanceof PayloadTooLargeError) return false;
  if (isUnrecognizedReply(err)) {
    // Keep the historical transport classification for a body that could
    // not be parsed. Worker paths check isUnrecognizedReply first, so this
    // classification never authorizes another irreversible effect.
    return err.reason === "malformed_body";
  }
  if (err instanceof NetworkError) return true;
  const status = statusOf(err);
  if (status === undefined || !KNOWN_ERROR_STATUSES.has(status)) return false;
  return status === 0 || status >= 500;
}

/** Engine `data.code` values defined for signal inbox refusals. */
export const SIGNAL_ERROR_CODES = [
  "conflict",
  "expired",
  "workflow_finished",
  "generation_closed",
  "inbox_full",
] as const;

export type SignalErrorCode = (typeof SIGNAL_ERROR_CODES)[number];

const SIGNAL_ERROR_CODE_SET: ReadonlySet<string> = new Set(SIGNAL_ERROR_CODES);

export function isSignalErrorCode(code: string): code is SignalErrorCode {
  return SIGNAL_ERROR_CODE_SET.has(code);
}

/**
 * Reads a signal refusal code from an engine message.
 *
 * NATS error data carries `code` directly. Connect errors carry the engine
 * message, which the Connect bridge formats as
 * `<operation> failed: <code>: <detail>`.
 */
export function signalErrorCodeFromMessage(message: unknown): SignalErrorCode | undefined {
  if (typeof message !== "string") return undefined;
  const match = /\bsignal\.[a-z]+ failed: ([a-z][a-z0-9_]*): /.exec(message);
  const code = match?.[1];
  return code !== undefined && SIGNAL_ERROR_CODE_SET.has(code)
    ? (code as SignalErrorCode)
    : undefined;
}

/**
 * Extracts the engine signal refusal code from a NATS or Connect error.
 * Returns undefined when the error is not a signal refusal.
 */
export function signalErrorCode(error: unknown): SignalErrorCode | undefined {
  const data = isUnrecognizedReply(error)
    ? error.data
    : (error as { response?: { data?: unknown } } | undefined)?.response?.data;
  if (isRecord(data)) {
    const code = data["code"];
    if (typeof code === "string" && SIGNAL_ERROR_CODE_SET.has(code)) {
      return code as SignalErrorCode;
    }
    const fromMessage = signalErrorCodeFromMessage(data["message"]);
    if (fromMessage !== undefined) return fromMessage;
  }
  if (typeof data === "string") {
    const fromMessage = signalErrorCodeFromMessage(data);
    if (fromMessage !== undefined) return fromMessage;
  }
  return error instanceof Error
    ? signalErrorCodeFromMessage(error.message)
    : undefined;
}

export function isLeaseConflict(err: unknown): boolean {
  return statusOf(err) === 409;
}

/** Wire code returned when a worker declaration lacks the task's function version. */
export const VERSION_MISMATCH_CODE = "version_mismatch";

/**
 * Whether a failed acquire is the engine's non-mutating version-admission
 * refusal. NATS exposes the structured reason; the Connect message carries
 * the same code in its text.
 */
export function isVersionMismatch(err: unknown): boolean {
  if (statusOf(err) !== 409) return false;
  const data = errorResponseData(err);
  if (isRecord(data)) {
    if (data["reason"] === VERSION_MISMATCH_CODE) return true;
    if (data["code"] === VERSION_MISMATCH_CODE) return true;
  }
  return data === VERSION_MISMATCH_CODE ||
    taskErrorDataFromMessage("task.acquire", 409, data) !== undefined;
}

/** Recognize only the Connect bridge's exact version-admission refusal. */
export function taskErrorDataFromMessage(
  kind: string,
  status: number,
  message: unknown,
): Record<string, string> | undefined {
  if (status !== 409 || (kind !== "task.acquire" && kind !== "task.create")) return undefined;
  if (typeof message !== "string" ||
      !message.startsWith(`${kind} failed: ${VERSION_MISMATCH_CODE}: `)) return undefined;
  return { code: VERSION_MISMATCH_CODE, reason: VERSION_MISMATCH_CODE, message };
}

/** The task requires a function version this worker did not declare. */
export class VersionMismatchError extends Error {
  readonly taskId: string;
  readonly version: number;

  constructor(taskId: string, version: number, cause?: unknown) {
    super(
      `task ${taskId} version ${version} requires a function version this worker does not serve`,
      { cause },
    );
    this.name = "VersionMismatchError";
    this.taskId = taskId;
    this.version = version;
  }
}

/** Thrown when the server answers a lease operation with a conflict because the task now belongs to another worker. */
export class LeaseLostError extends Error {
  readonly taskId: string;
  readonly version: number;

  constructor(taskId: string, version: number, cause?: unknown) {
    super(`lease on task ${taskId} version ${version} moved to another worker`, { cause });
    this.name = "LeaseLostError";
    this.taskId = taskId;
    this.version = version;
  }
}

/** Wire code returned when a retry decision names a different retained policy. */
export const RETRY_POLICY_MISMATCH_CODE = "retry_policy_mismatch";

/**
 * The engine retained a retry budget owned by a different policy. The run is
 * failed terminally instead of executing under an incompatible budget.
 */
export class RetryPolicyMismatchError extends Error {
  readonly taskId: string;
  readonly version: number;
  readonly expectedPolicyId: string | undefined;
  readonly providedPolicyId: string | undefined;

  constructor(
    taskId: string,
    version: number,
    expectedPolicyId: string | undefined,
    providedPolicyId: string | undefined,
    cause?: unknown,
  ) {
    super(
      `retry policy mismatch on task ${taskId}: retained ` +
        `${expectedPolicyId ?? "unknown"}, worker registered ${providedPolicyId ?? "unknown"}`,
      { cause },
    );
    this.name = "RetryPolicyMismatchError";
    this.taskId = taskId;
    this.version = version;
    this.expectedPolicyId = expectedPolicyId;
    this.providedPolicyId = providedPolicyId;
  }
}

/**
 * A custom retry policy was registered without an explicit stable identity.
 * Built-in policies derive one; custom policies must set `policyId` before
 * registration or worker construction.
 */
export class RetryPolicyConfigurationError extends TypeError {
  readonly policyId: string | undefined;

  constructor(message: string, policyId: string | undefined) {
    super(message);
    this.name = "RetryPolicyConfigurationError";
    this.policyId = policyId;
  }
}

function errorResponseData(error: unknown): unknown {
  return (error as { response?: { data?: unknown } } | undefined)?.response?.data;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  if (typeof value !== "object") return false;
  if (value === null) return false;
  return !Array.isArray(value);
}

function messageCarriesMismatchCode(message: string): boolean {
  return message.includes(RETRY_POLICY_MISMATCH_CODE);
}

/** Whether a failed release carries the engine's retry policy mismatch code. */
export function isRetryPolicyMismatch(error: unknown): boolean {
  if (statusOf(error) !== 409) return false;
  const data = errorResponseData(error);
  if (isRecord(data)) {
    if (data["code"] === RETRY_POLICY_MISMATCH_CODE) return true;
  }
  if (typeof data === "string") {
    if (messageCarriesMismatchCode(data)) return true;
  }
  if (!(error instanceof Error)) return false;
  return messageCarriesMismatchCode(error.message);
}

/** Retained and provided policy ids carried by a mismatch reply, when present. */
export function retryPolicyMismatchIds(error: unknown): {
  expectedPolicyId: string | undefined;
  providedPolicyId: string | undefined;
} {
  const data = errorResponseData(error);
  if (!isRecord(data)) {
    return { expectedPolicyId: undefined, providedPolicyId: undefined };
  }
  const record = data;
  return {
    expectedPolicyId:
      typeof record["expectedPolicyId"] === "string"
        ? record["expectedPolicyId"]
        : undefined,
    providedPolicyId:
      typeof record["providedPolicyId"] === "string"
        ? record["providedPolicyId"]
        : undefined,
  };
}

export const ERROR_HEADER = "workflow:error";
export const INTERRUPTED = "interrupted";
export const INVALID_INPUT = "invalid_input";

/**
 * A typed workflow's runtime input validator rejected a decoded task input.
 * The worker settles this failure without invoking the handler or consuming a
 * retry attempt.
 */
export class WorkflowInputValidationError extends Error {
  readonly workflowName: string;

  constructor(workflowName: string, reason: unknown) {
    const detail = reason instanceof Error
      ? reason.message
      : typeof reason === "string"
        ? reason
        : "the input validator rejected the value";
    super(`input validation failed for workflow "${workflowName}": ${detail}`, { cause: reason });
    this.name = "WorkflowInputValidationError";
    this.workflowName = workflowName;
  }
}

export function invalidInputFailureValue(error: WorkflowInputValidationError): Value {
  return {
    headers: {
      [ERROR_HEADER]: INVALID_INPUT,
      error: JSON.stringify({ name: error.name, message: error.message }),
    },
  };
}

/**
 * Raised when an effect registered as not idempotent started and left no
 * recorded outcome, so it may or may not have happened.
 */
export class InterruptedError extends Error {
  readonly childId: string;

  constructor(childId: string) {
    super(`effect ${childId} was interrupted and may or may not have happened`);
    this.name = "InterruptedError";
    this.childId = childId;
  }
}

export function interruptedValue(): Value {
  return { headers: { [ERROR_HEADER]: INTERRUPTED } };
}

export function isInterruptedValue(value: Value | undefined): boolean {
  return value?.headers?.[ERROR_HEADER] === INTERRUPTED;
}

export const PAYLOAD_TOO_LARGE_CODE = "payload_too_large";
const PAYLOAD_OPERATION_HEADER = "workflow:payload_operation";
const PAYLOAD_SIZE_HEADER = "workflow:payload_size";
const PAYLOAD_LIMIT_HEADER = "workflow:payload_limit";
const PAYLOAD_KIND_HEADER = "workflow:payload_kind";

/**
 * Compact terminal settlement used when the function result itself cannot be
 * stored. The value never carries the rejected result.
 */
export function payloadTooLargeFailureValue(error: PayloadTooLargeError): Value {
  return {
    headers: {
      [ERROR_HEADER]: PAYLOAD_TOO_LARGE_CODE,
      [PAYLOAD_OPERATION_HEADER]: error.operation,
      [PAYLOAD_LIMIT_HEADER]: String(error.limit),
      [PAYLOAD_KIND_HEADER]: error.kind,
      ...(error.size !== undefined
        ? { [PAYLOAD_SIZE_HEADER]: String(error.size) }
        : {}),
    },
  };
}

/** Rebuilds the typed error from the compact worker settlement, if present. */
export function payloadTooLargeFromValue(
  value: Value | undefined,
): PayloadTooLargeError | undefined {
  const headers = value?.headers;
  if (headers?.[ERROR_HEADER] !== PAYLOAD_TOO_LARGE_CODE) return undefined;
  const limit = byteCount(headers[PAYLOAD_LIMIT_HEADER] ?? "");
  if (limit === undefined) return undefined;
  const kind = headers[PAYLOAD_KIND_HEADER];
  if (kind !== "transport" && kind !== "state") return undefined;
  const sizeText = headers[PAYLOAD_SIZE_HEADER];
  let size: number | undefined;
  if (sizeText !== undefined) {
    size = byteCount(sizeText);
    if (size === undefined) return undefined;
  }
  return new PayloadTooLargeError({
    operation: headers[PAYLOAD_OPERATION_HEADER] ?? "task.fulfill",
    size,
    limit,
    kind,
  });
}

export function retryPolicyMismatchValue(error: RetryPolicyMismatchError): Value {
  return {
    headers: {
      [ERROR_HEADER]: RETRY_POLICY_MISMATCH_CODE,
      error: JSON.stringify({
        name: error.name,
        code: RETRY_POLICY_MISMATCH_CODE,
        message: error.message,
        ...(error.expectedPolicyId !== undefined
          ? { expectedPolicyId: error.expectedPolicyId }
          : {}),
        ...(error.providedPolicyId !== undefined
          ? { providedPolicyId: error.providedPolicyId }
          : {}),
      }),
    },
  };
}

// ---- Durable run cancellation errors ----

export const CANCEL_NOT_FOUND_CODE = "not_found";
export const CANCEL_UNSUPPORTED_REASON_VERSION_CODE =
  "unsupported_reason_version";
export const CANCEL_ID_CONFLICT_CODE = "cancel_id_conflict";
export const CANCEL_NOT_ACQUIRED_CODE = "not_acquired";
export const CANCEL_LEASE_HOLDER_MISMATCH_CODE = "lease_holder_mismatch";
export const CANCEL_ACK_CONFLICT_CODE = "ack_conflict";
export const CANCEL_RECONCILE_CONFLICT_CODE = "reconcile_conflict";
export const CANCEL_PARENT_CANCELED_CODE = "parent_canceled";

export const CANCEL_ERROR_CODES = [
  CANCEL_NOT_FOUND_CODE,
  CANCEL_UNSUPPORTED_REASON_VERSION_CODE,
  CANCEL_ID_CONFLICT_CODE,
  CANCEL_NOT_ACQUIRED_CODE,
  CANCEL_LEASE_HOLDER_MISMATCH_CODE,
  CANCEL_ACK_CONFLICT_CODE,
  CANCEL_RECONCILE_CONFLICT_CODE,
  CANCEL_PARENT_CANCELED_CODE,
] as const;

export type CancelErrorCode = (typeof CANCEL_ERROR_CODES)[number];

const CANCEL_ERROR_CODE_SET: ReadonlySet<string> = new Set(CANCEL_ERROR_CODES);

export interface CancellationErrorOptions {
  status: number;
  kind: string;
  data?: unknown;
  /** Retained cancellation record, when the engine returned one. */
  cancellation?: CancellationRecord;
  cause?: unknown;
}

/** Base class for a documented durable cancellation refusal. */
export class CancellationError extends Error {
  readonly code: CancelErrorCode;
  readonly status: number;
  readonly kind: string;
  readonly data: unknown;
  readonly cancellation: CancellationRecord | undefined;

  constructor(
    code: CancelErrorCode,
    message: string,
    options: CancellationErrorOptions,
  ) {
    super(message, options.cause === undefined ? undefined : { cause: options.cause });
    this.name = new.target.name;
    this.code = code;
    this.status = options.status;
    this.kind = options.kind;
    this.data = options.data;
    this.cancellation = options.cancellation;
  }

  /** Alias for the retained cancellation record. */
  get record(): CancellationRecord | undefined {
    return this.cancellation;
  }
}

export class CancellationNotFoundError extends CancellationError {
  constructor(options: CancellationErrorOptions) {
    super(CANCEL_NOT_FOUND_CODE, "cancellation record not found", options);
  }
}

export class UnsupportedReasonVersionError extends CancellationError {
  constructor(options: CancellationErrorOptions) {
    super(
      CANCEL_UNSUPPORTED_REASON_VERSION_CODE,
      "cancellation reason version is not supported",
      options,
    );
  }
}

export class CancelIdConflictError extends CancellationError {
  constructor(options: CancellationErrorOptions) {
    super(
      CANCEL_ID_CONFLICT_CODE,
      "cancelId was already used with a different intent",
      options,
    );
  }
}

export class CancellationNotAcquiredError extends CancellationError {
  constructor(options: CancellationErrorOptions) {
    super(
      CANCEL_NOT_ACQUIRED_CODE,
      "run was never acquired and has no worker acknowledgement",
      options,
    );
  }
}

export class LeaseHolderMismatchError extends CancellationError {
  constructor(options: CancellationErrorOptions) {
    super(
      CANCEL_LEASE_HOLDER_MISMATCH_CODE,
      "only the recorded lease holder may acknowledge cancellation",
      options,
    );
  }
}

export class AckConflictError extends CancellationError {
  constructor(options: CancellationErrorOptions) {
    super(
      CANCEL_ACK_CONFLICT_CODE,
      "cancellation was already acknowledged with a different body",
      options,
    );
  }
}

export class ReconcileConflictError extends CancellationError {
  constructor(options: CancellationErrorOptions) {
    super(
      CANCEL_RECONCILE_CONFLICT_CODE,
      "cancellation was already reconciled with a different body",
      options,
    );
  }
}

export class ParentCanceledError extends CancellationError {
  readonly parentId: string;

  constructor(parentId: string, options: CancellationErrorOptions) {
    super(
      CANCEL_PARENT_CANCELED_CODE,
      `parent run "${parentId}" is canceled`,
      options,
    );
    this.parentId = parentId;
  }

  /** Alias for parentId. */
  get parent(): string {
    return this.parentId;
  }
}

/** The next durable context operation after cancellation observation. */
export class RunCanceledError extends Error {
  readonly code = "run_canceled";
  readonly runId: string;
  readonly parentId: string | undefined;
  readonly notice: CancellationNotice | CancellationRecord | undefined;

  constructor(
    runId: string,
    options: {
      parentId?: string | undefined;
      notice?: CancellationNotice | CancellationRecord | undefined;
    } = {},
  ) {
    super(`run canceled: ${runId}`);
    this.name = "RunCanceledError";
    this.runId = runId;
    this.parentId = options.parentId;
    this.notice = options.notice;
  }
}

export class CleanupHookAlreadyRegisteredError extends Error {
  readonly runId: string;

  constructor(runId: string) {
    super(`a cleanup hook is already registered for run "${runId}"`);
    this.name = "CleanupHookAlreadyRegisteredError";
    this.runId = runId;
  }
}

// ---- Durable run compensation errors ----

export const COMPENSATION_NOT_FOUND_CODE = "not_found";
export const COMPENSATION_ACTION_NOT_FOUND_CODE = "compensation_action_not_found";
export const COMPENSATION_UNSUPPORTED_VERSION_CODE =
  "unsupported_compensation_version";
export const COMPENSATION_PLAN_CONFLICT_CODE = "compensation_plan_conflict";
export const COMPENSATION_INVALID_PLAN_CODE = "invalid_compensation_plan";
export const COMPENSATION_ACTION_OUTCOME_CONFLICT_CODE =
  "compensation_action_outcome_conflict";
export const COMPENSATION_OPEN_CODE = "compensation_open";
export const COMPENSATION_CLOSED_CODE = "compensation_closed";
export const COMPENSATION_INTERVENTION_CONFLICT_CODE = "intervention_conflict";
export const COMPENSATION_RESOLUTION_CONFLICT_CODE = "resolution_conflict";
export const COMPENSATION_INVALID_RESOLUTION_CODE = "invalid_resolution";
export const COMPENSATION_RUN_NOT_PENDING_CODE = "run_not_pending";
export const COMPENSATION_NOT_ACQUIRED_CODE = "not_acquired";
export const COMPENSATION_LEASE_HOLDER_MISMATCH_CODE = "lease_holder_mismatch";

export const COMPENSATION_ERROR_CODES = [
  COMPENSATION_NOT_FOUND_CODE,
  COMPENSATION_ACTION_NOT_FOUND_CODE,
  COMPENSATION_UNSUPPORTED_VERSION_CODE,
  COMPENSATION_PLAN_CONFLICT_CODE,
  COMPENSATION_INVALID_PLAN_CODE,
  COMPENSATION_ACTION_OUTCOME_CONFLICT_CODE,
  COMPENSATION_OPEN_CODE,
  COMPENSATION_CLOSED_CODE,
  COMPENSATION_INTERVENTION_CONFLICT_CODE,
  COMPENSATION_RESOLUTION_CONFLICT_CODE,
  COMPENSATION_INVALID_RESOLUTION_CODE,
  COMPENSATION_RUN_NOT_PENDING_CODE,
  COMPENSATION_NOT_ACQUIRED_CODE,
  COMPENSATION_LEASE_HOLDER_MISMATCH_CODE,
] as const;

export type CompensationErrorCode = (typeof COMPENSATION_ERROR_CODES)[number];

const COMPENSATION_ERROR_CODE_SET: ReadonlySet<string> = new Set(
  COMPENSATION_ERROR_CODES,
);

export interface CompensationErrorOptions {
  status: number;
  kind: string;
  data?: unknown;
  /** Retained compensation record, when one was returned or read. */
  compensation?: CompensationRecord;
  cause?: unknown;
}

/** Base class for a documented durable compensation refusal. */
export class CompensationError extends Error {
  readonly code: CompensationErrorCode;
  readonly status: number;
  readonly kind: string;
  readonly data: unknown;
  readonly compensation: CompensationRecord | undefined;

  constructor(
    code: CompensationErrorCode,
    message: string,
    options: CompensationErrorOptions,
  ) {
    super(message, options.cause === undefined ? undefined : { cause: options.cause });
    this.name = new.target.name;
    this.code = code;
    this.status = options.status;
    this.kind = options.kind;
    this.data = options.data;
    this.compensation = options.compensation;
  }

  /** Alias for the retained compensation record. */
  get record(): CompensationRecord | undefined {
    return this.compensation;
  }
}

export class CompensationNotFoundError extends CompensationError {
  constructor(options: CompensationErrorOptions) {
    super(COMPENSATION_NOT_FOUND_CODE, "compensation record not found", options);
  }
}

export class CompensationActionNotFoundError extends CompensationError {
  constructor(options: CompensationErrorOptions) {
    super(
      COMPENSATION_ACTION_NOT_FOUND_CODE,
      "compensation action not found",
      options,
    );
  }
}

export class UnsupportedCompensationVersionError extends CompensationError {
  constructor(options: CompensationErrorOptions) {
    super(
      COMPENSATION_UNSUPPORTED_VERSION_CODE,
      "compensation record version is not supported",
      options,
    );
  }
}

export class CompensationPlanConflictError extends CompensationError {
  constructor(options: CompensationErrorOptions) {
    super(
      COMPENSATION_PLAN_CONFLICT_CODE,
      "a different compensation plan was already declared",
      options,
    );
  }
}

export class InvalidCompensationPlanError extends CompensationError {
  constructor(options: CompensationErrorOptions) {
    super(
      COMPENSATION_INVALID_PLAN_CODE,
      "compensation plan is invalid",
      options,
    );
  }
}

export class CompensationActionOutcomeConflictError extends CompensationError {
  constructor(options: CompensationErrorOptions) {
    super(
      COMPENSATION_ACTION_OUTCOME_CONFLICT_CODE,
      "compensation action already has a different outcome",
      options,
    );
  }
}

/** Root settlement was refused because compensation is still open. */
export class CompensationOpenError extends CompensationError {
  constructor(options: CompensationErrorOptions) {
    super(
      COMPENSATION_OPEN_CODE,
      "root settlement is refused while compensation is open",
      options,
    );
  }
}

export class CompensationClosedError extends CompensationError {
  constructor(options: CompensationErrorOptions) {
    super(COMPENSATION_CLOSED_CODE, "compensation is terminal", options);
  }
}

export class CompensationInterventionConflictError extends CompensationError {
  constructor(options: CompensationErrorOptions) {
    super(
      COMPENSATION_INTERVENTION_CONFLICT_CODE,
      "compensation already has a different intervention",
      options,
    );
  }
}

export class ResolutionConflictError extends CompensationError {
  constructor(options: CompensationErrorOptions) {
    super(
      COMPENSATION_RESOLUTION_CONFLICT_CODE,
      "compensation intervention was already resolved differently",
      options,
    );
  }
}

export class InvalidResolutionError extends CompensationError {
  constructor(options: CompensationErrorOptions) {
    super(
      COMPENSATION_INVALID_RESOLUTION_CODE,
      "resolution is not allowed for this intervention",
      options,
    );
  }
}

export class CompensationRunNotPendingError extends CompensationError {
  constructor(options: CompensationErrorOptions) {
    super(
      COMPENSATION_RUN_NOT_PENDING_CODE,
      "compensation requires a pending run",
      options,
    );
  }
}

export class CompensationNotAcquiredError extends CompensationError {
  constructor(options: CompensationErrorOptions) {
    super(
      COMPENSATION_NOT_ACQUIRED_CODE,
      "run has no acquired lease",
      options,
    );
  }
}

export class CompensationLeaseHolderMismatchError extends CompensationError {
  constructor(options: CompensationErrorOptions) {
    super(
      COMPENSATION_LEASE_HOLDER_MISMATCH_CODE,
      "only the current lease holder may write compensation",
      options,
    );
  }
}

function compensationErrorCode(error: unknown): CompensationErrorCode | undefined {
  const data = errorResponseData(error);
  let code: string | undefined;
  if (isRecord(data) && typeof data["code"] === "string") {
    code = data["code"];
  } else if (typeof data === "string") {
    code = /failed: ([a-z][a-z0-9_]*): /.exec(data)?.[1];
  }
  if (code === undefined && error instanceof Error) {
    code = /failed: ([a-z][a-z0-9_]*): /.exec(error.message)?.[1];
  }
  if (code === undefined) return undefined;
  return COMPENSATION_ERROR_CODE_SET.has(code)
    ? (code as CompensationErrorCode)
    : undefined;
}

function compensationRecordOf(error: unknown): CompensationRecord | undefined {
  const data = errorResponseData(error);
  if (!isRecord(data)) return undefined;
  const record = data["compensation"];
  return isRecord(record) ? (record as unknown as CompensationRecord) : undefined;
}

function makeCompensationError(
  code: CompensationErrorCode,
  options: CompensationErrorOptions,
): CompensationError {
  switch (code) {
    case COMPENSATION_NOT_FOUND_CODE:
      return new CompensationNotFoundError(options);
    case COMPENSATION_ACTION_NOT_FOUND_CODE:
      return new CompensationActionNotFoundError(options);
    case COMPENSATION_UNSUPPORTED_VERSION_CODE:
      return new UnsupportedCompensationVersionError(options);
    case COMPENSATION_PLAN_CONFLICT_CODE:
      return new CompensationPlanConflictError(options);
    case COMPENSATION_INVALID_PLAN_CODE:
      return new InvalidCompensationPlanError(options);
    case COMPENSATION_ACTION_OUTCOME_CONFLICT_CODE:
      return new CompensationActionOutcomeConflictError(options);
    case COMPENSATION_OPEN_CODE:
      return new CompensationOpenError(options);
    case COMPENSATION_CLOSED_CODE:
      return new CompensationClosedError(options);
    case COMPENSATION_INTERVENTION_CONFLICT_CODE:
      return new CompensationInterventionConflictError(options);
    case COMPENSATION_RESOLUTION_CONFLICT_CODE:
      return new ResolutionConflictError(options);
    case COMPENSATION_INVALID_RESOLUTION_CODE:
      return new InvalidResolutionError(options);
    case COMPENSATION_RUN_NOT_PENDING_CODE:
      return new CompensationRunNotPendingError(options);
    case COMPENSATION_NOT_ACQUIRED_CODE:
      return new CompensationNotAcquiredError(options);
    case COMPENSATION_LEASE_HOLDER_MISMATCH_CODE:
      return new CompensationLeaseHolderMismatchError(options);
  }
}

/**
 * Maps a documented compensation refusal to its typed error. Returns
 * undefined for every non-compensation failure.
 */
export function mapCompensationError(
  error: unknown,
  kind: string,
  retained?: CompensationRecord,
): CompensationError | undefined {
  const code = compensationErrorCode(error);
  if (code === undefined) return undefined;
  const record = retained ?? compensationRecordOf(error);
  return makeCompensationError(code, {
    status: statusOf(error) ?? 0,
    kind,
    data: errorResponseData(error),
    ...(record !== undefined ? { compensation: record } : {}),
    cause: error,
  });
}

// Compatibility aliases for callers that prefer the shorter names.
export {
  InvalidResolutionError as CompensationInvalidResolutionError,
  CompensationLeaseHolderMismatchError as CompensationLeaseMismatchError,
};

/**
 * Reads a documented cancellation refusal code from a NATS or Connect error.
 * Connect carries the code in its `<operation> failed: <code>: <detail>`
 * message; NATS carries it in structured error data.
 */
export function cancellationErrorCode(
  error: unknown,
): CancelErrorCode | undefined {
  const data = errorResponseData(error);
  let code: string | undefined;
  if (isRecord(data) && typeof data["code"] === "string") {
    code = data["code"];
  } else if (typeof data === "string") {
    code = /failed: ([a-z][a-z0-9_]*): /.exec(data)?.[1];
  }
  if (code === undefined && error instanceof Error) {
    code = /failed: ([a-z][a-z0-9_]*): /.exec(error.message)?.[1];
  }
  if (code === undefined) return undefined;
  return CANCEL_ERROR_CODE_SET.has(code) ? (code as CancelErrorCode) : undefined;
}

function cancellationRecordOf(error: unknown): CancellationRecord | undefined {
  const data = errorResponseData(error);
  if (!isRecord(data)) return undefined;
  const record = data["cancellation"];
  return isRecord(record) ? (record as unknown as CancellationRecord) : undefined;
}

function parentOf(error: unknown): string | undefined {
  const data = errorResponseData(error);
  if (!isRecord(data)) return undefined;
  return typeof data["parent"] === "string" ? data["parent"] : undefined;
}

/**
 * Maps a documented cancellation refusal to its typed error. Returns
 * undefined for every non-cancellation failure so existing behavior is
 * unchanged.
 */
export function mapCancellationError(
  error: unknown,
  kind: string,
  context: { parentId?: string | undefined } = {},
): CancellationError | undefined {
  const code = cancellationErrorCode(error);
  if (code === undefined) return undefined;
  const status = statusOf(error) ?? 0;
  const data = errorResponseData(error);
  const base: CancellationErrorOptions = {
    status,
    kind,
    data,
    cause: error,
  };
  const record = cancellationRecordOf(error);
  if (record !== undefined) base.cancellation = record;
  switch (code) {
    case CANCEL_NOT_FOUND_CODE:
      return new CancellationNotFoundError(base);
    case CANCEL_UNSUPPORTED_REASON_VERSION_CODE:
      return new UnsupportedReasonVersionError(base);
    case CANCEL_ID_CONFLICT_CODE:
      return new CancelIdConflictError(base);
    case CANCEL_NOT_ACQUIRED_CODE:
      return new CancellationNotAcquiredError(base);
    case CANCEL_LEASE_HOLDER_MISMATCH_CODE:
      return new LeaseHolderMismatchError(base);
    case CANCEL_ACK_CONFLICT_CODE:
      return new AckConflictError(base);
    case CANCEL_RECONCILE_CONFLICT_CODE:
      return new ReconcileConflictError(base);
    case CANCEL_PARENT_CANCELED_CODE:
      return new ParentCanceledError(
        parentOf(error) ?? context.parentId ?? "",
        base,
      );
  }
}
