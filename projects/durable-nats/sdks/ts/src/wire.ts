/**
 * Wire types mirroring the durable-nats server protocol.
 *
 * Field names MUST match the server's JSON exactly (camelCase, colon-namespaced
 * keys like "workflow:origin"). The VERSION string must stay in sync with
 * protocol.rs.
 */

export const VERSION = "2026-04-01";
export const JOURNAL_LIMIT = 32;

/** Longest accepted deployment function version, in bytes. */
export const FUNCTION_VERSION_MAX_LEN = 64;

/** Maximum number of (function, version) pairs one worker declaration carries. */
export const MAX_WORKER_DECLARATION_PAIRS = 256;

/**
 * Validates an opaque deployment function version. Versions are
 * case-sensitive tokens compared by exact equality, never ordered.
 */
export function validateFunctionVersion(value: string): void {
  const valid = typeof value === "string" &&
    new RegExp(`^[A-Za-z0-9_-]{1,${FUNCTION_VERSION_MAX_LEN}}$`).test(value);
  if (!valid) {
    throw new RangeError(
      `function version must match [A-Za-z0-9_-]{1,${FUNCTION_VERSION_MAX_LEN}}, got ${JSON.stringify(value)}`,
    );
  }
}

// ---- Low-level value types ----

/** Opaque encoded payload carried in a promise param or value slot. */
export interface Value {
  headers?: Record<string, string>;
  data?: string;
}

/** Key-value tags attached to promises and schedules. */
export type Tags = Record<string, string>;

// ---- Domain types ----

/**
 * A durable promise as returned by the server.
 * Named DurablePromise to avoid collision with the native Promise type.
 */
export interface DurablePromise {
  id: string;
  state: "pending" | "resolved" | "rejected" | "rejected_canceled" | "rejected_timedout";
  param: Value;
  value: Value;
  tags: Tags;
  timeoutAt: number;
  createdAt: number;
  settledAt?: number;
  /**
   * Origin-scoped settlement order. Absent while pending, and on records that
   * were settled before the engine assigned settlement sequences.
   */
  readonly settlementSeq?: number;
}

export function isPending(p: DurablePromise): boolean {
  return p.state === "pending";
}

export function isSettled(p: DurablePromise): boolean {
  return p.state !== "pending";
}

/** Failure classes the engine retains on a task retry envelope. */
export type RetryFailureClass =
  | "business"
  | "infrastructure"
  | "lease_loss"
  | "cancellation"
  | "timeout"
  | "unknown_provider_outcome";

export const RETRY_FAILURE_CLASSES: readonly RetryFailureClass[] = [
  "business",
  "infrastructure",
  "lease_loss",
  "cancellation",
  "timeout",
  "unknown_provider_outcome",
];

/** Engine capability that retains the application retry budget on the task. */
export const RETRY_ACCOUNTING_CAPABILITY = "task.retry_accounting.v1";

/** Maximum UTF-8 byte length of a retry policy identity. */
export const RETRY_POLICY_ID_MAX_BYTES = 256;

/** Maximum relative retry delay accepted by the engine, in milliseconds. */
export const RETRY_AFTER_MAX_MS = 31_536_000_000;

/** Run-wide application retry state retained by the engine. */
export interface TaskRetryEnvelope {
  /** Application failures charged to the retained policy. */
  readonly attemptCount?: number;
  /** Stable identity of the policy that owns the count. */
  readonly policyId?: string;
  /** Most recent failure classification. */
  readonly failureClass?: RetryFailureClass;
  /** Engine-authoritative earliest retry time, in epoch milliseconds. */
  readonly nextRetryAt?: number;
}

/** One retry decision committed with a task release. */
export interface TaskRetryDecision {
  readonly policyId: string;
  readonly failureClass: RetryFailureClass;
  /** Relative delay in milliseconds. The engine applies it to its own clock. */
  readonly retryAfter: number;
}

/** Why a versioned task was parked after dispatch. */
export type TaskParkingReason = "version_unavailable";

/** Retained diagnostics for a versioned task that was dispatched, not acquired. */
export interface TaskParking {
  readonly reason: TaskParkingReason;
  readonly function: string;
  readonly version: string;
  readonly subject: string;
  readonly dispatchCount: number;
  readonly lastDispatchAt: number;
}

/** One (function, version) pair a worker serves. A missing version is legacy. */
export interface WorkerFunction {
  readonly function: string;
  readonly version?: string;
}

/** Validates the shape and bound of a worker declaration. */
export function validateWorkerDeclaration(
  declaration: readonly WorkerFunction[],
): void {
  if (declaration.length > MAX_WORKER_DECLARATION_PAIRS) {
    throw new RangeError(
      `worker declaration exceeds ${MAX_WORKER_DECLARATION_PAIRS} pairs`,
    );
  }
  for (const pair of declaration) {
    if (typeof pair.function !== "string" || pair.function.length === 0) {
      throw new TypeError("worker declaration function must not be empty");
    }
    if (pair.version !== undefined) validateFunctionVersion(pair.version);
  }
}

/** Task as returned by the server. */
export interface Task extends TaskRetryEnvelope {
  id: string;
  state: string;
  version: number;
  resumes: string[];
  ttl?: number;
  pid?: string;
  /** Engine-owned acquisition count. Absent until the first acquisition. */
  readonly attempt?: number;
  /** Present only while a versioned task waits for a compatible worker. */
  readonly parked?: TaskParking;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  if (typeof value !== "object") return false;
  if (value === null) return false;
  return !Array.isArray(value);
}

function isInteger(value: unknown): value is number {
  if (typeof value !== "number") return false;
  return Number.isSafeInteger(value);
}

function isPresent(value: unknown): boolean {
  if (value === undefined) return false;
  return value !== null;
}

function parseProtoString(value: unknown, pattern: RegExp): number | undefined {
  if (typeof value !== "string") return undefined;
  if (!pattern.test(value)) return undefined;
  const parsed = Number(value);
  return Number.isSafeInteger(parsed) ? parsed : undefined;
}

function decodePolicyId(value: unknown): string {
  if (typeof value !== "string") {
    throw new TypeError("retry policy id must be a string");
  }
  if (value.length === 0) {
    throw new RangeError("retry policy id must not be empty");
  }
  if (new TextEncoder().encode(value).length > RETRY_POLICY_ID_MAX_BYTES) {
    throw new RangeError("retry policy id is too long");
  }
  if (value.includes("\0")) {
    throw new RangeError("retry policy id must not contain null bytes");
  }
  return value;
}

function decodeFailureClass(value: unknown): RetryFailureClass {
  if (
    typeof value !== "string" ||
    !(RETRY_FAILURE_CLASSES as readonly string[]).includes(value)
  ) {
    throw new RangeError("unknown retry failure class");
  }
  return value as RetryFailureClass;
}

function decodeUnsignedCounter(
  value: unknown,
  field: string,
  protoInt64: boolean,
): number {
  if (protoInt64) {
    const parsed = parseProtoString(value, /^\d+$/);
    if (parsed !== undefined) return parsed;
  }
  if (!isInteger(value)) {
    throw new RangeError(`${field} must be a non-negative integer`);
  }
  if (value < 0) {
    throw new RangeError(`${field} must be a non-negative integer`);
  }
  return value;
}

function decodeSignedInteger(
  value: unknown,
  field: string,
  protoInt64: boolean,
): number {
  if (protoInt64) {
    const parsed = parseProtoString(value, /^-?\d+$/);
    if (parsed !== undefined) return parsed;
  }
  if (!isInteger(value)) {
    throw new RangeError(`${field} must be an integer`);
  }
  return value;
}

export interface RetryEnvelopeDecodeOptions {
  /**
   * Accept the decimal-string int64/uint64 representation used by proto3 JSON.
   * The engine's own JSON records use numbers.
   */
  readonly protoInt64?: boolean;
}

/**
 * Reads the optional parking diagnostics on a task record. Null and absent
 * both mean the task is not parked.
 */
export function decodeTaskParking(
  value: unknown,
  options: RetryEnvelopeDecodeOptions = {},
): TaskParking | undefined {
  if (value === undefined || value === null) return undefined;
  if (!isRecord(value)) throw new TypeError("task parking must be an object");
  if (value["reason"] !== "version_unavailable") {
    throw new RangeError("unknown task parking reason");
  }
  if (typeof value["function"] !== "string") {
    throw new TypeError("task parking function must be a string");
  }
  if (typeof value["version"] !== "string") {
    throw new TypeError("task parking version must be a string");
  }
  if (typeof value["subject"] !== "string") {
    throw new TypeError("task parking subject must be a string");
  }
  const protoInt64 = options.protoInt64 === true;
  return {
    reason: "version_unavailable",
    function: value["function"],
    version: value["version"],
    subject: value["subject"],
    dispatchCount: decodeUnsignedCounter(
      value["dispatchCount"],
      "dispatchCount",
      protoInt64,
    ),
    lastDispatchAt: decodeSignedInteger(
      value["lastDispatchAt"],
      "lastDispatchAt",
      protoInt64,
    ),
  };
}

/**
 * Reads the optional retry envelope from a task record. Null and absent fields
 * both mean no retained state, matching the engine's optional fields.
 */
export function decodeRetryEnvelope(
  value: unknown,
  options: RetryEnvelopeDecodeOptions = {},
): TaskRetryEnvelope {
  if (!isRecord(value)) throw new TypeError("task record must be an object");
  const protoInt64 = options.protoInt64 === true;
  const envelope: {
    attemptCount?: number;
    policyId?: string;
    failureClass?: RetryFailureClass;
    nextRetryAt?: number;
  } = {};
  const attemptCount = value["attemptCount"];
  if (isPresent(attemptCount)) {
    envelope.attemptCount = decodeUnsignedCounter(
      attemptCount,
      "attemptCount",
      protoInt64,
    );
  }
  const policyId = value["policyId"];
  if (isPresent(policyId)) {
    envelope.policyId = decodePolicyId(policyId);
  }
  const failureClass = value["failureClass"];
  if (isPresent(failureClass)) {
    envelope.failureClass = decodeFailureClass(failureClass);
  }
  const nextRetryAt = value["nextRetryAt"];
  if (isPresent(nextRetryAt)) {
    envelope.nextRetryAt = decodeSignedInteger(nextRetryAt, "nextRetryAt", protoInt64);
  }
  return envelope;
}

/**
 * Reads an optional retry decision from a release request. Null and absent
 * both mean the release does not charge the application retry budget.
 */
export function decodeTaskRetryDecision(value: unknown): TaskRetryDecision | undefined {
  if (value === undefined || value === null) return undefined;
  if (!isRecord(value)) throw new TypeError("retry decision must be an object");
  const policyId = decodePolicyId(value["policyId"]);
  const failureClass = decodeFailureClass(value["failureClass"]);
  const retryAfter = value["retryAfter"];
  if (!isInteger(retryAfter) || retryAfter < 0 || retryAfter > RETRY_AFTER_MAX_MS) {
    throw new RangeError("retryAfter must be an integer from 0 through 31536000000");
  }
  return { policyId, failureClass, retryAfter };
}

/** Validates a complete task record, including the optional retry envelope. */
export function decodeTaskRecord(value: unknown): Task {
  if (!isRecord(value)) throw new TypeError("task record must be an object");
  if (typeof value["id"] !== "string") throw new TypeError("task id must be a string");
  if (typeof value["state"] !== "string") {
    throw new TypeError("task state must be a string");
  }
  if (!isInteger(value["version"])) throw new TypeError("task version must be an integer");
  if (!Array.isArray(value["resumes"])) throw new TypeError("task resumes must be an array");
  const task = { ...value } as unknown as {
    attempt?: number;
    attemptCount?: number;
    policyId?: string;
    failureClass?: RetryFailureClass;
    nextRetryAt?: number;
  } & Record<string, unknown>;
  const attempt = value["attempt"];
  delete task.attempt;
  delete task.attemptCount;
  delete task.policyId;
  delete task.failureClass;
  delete task.nextRetryAt;
  delete task.parked;
  if (isPresent(attempt)) {
    task.attempt = decodeUnsignedCounter(attempt, "attempt", false);
  }
  const parked = decodeTaskParking(value["parked"]);
  if (parked !== undefined) {
    task.parked = parked;
  }
  return Object.assign(task, decodeRetryEnvelope(value)) as unknown as Task;
}

// ---- Request / Response head types ----

/**
 * Head sent with every client request.
 * Note: "workflow:origin" is a literal colon-separated key; it requires
 * bracket access in TypeScript.
 */
export interface RequestHead {
  corrId: string;
  version: string;
  "workflow:origin"?: string;
  "workflow:debug_time"?: number;
}

export interface ResponseHead {
  corrId: string;
  status: number;
  version: string;
}

// ---- Envelope ----

/** Full request envelope sent over NATS. */
export interface RequestEnvelope<D = unknown> {
  kind: string;
  head: RequestHead;
  data: D;
}

/** Full response envelope received from the server. */
export interface ResponseEnvelope<D = unknown> {
  kind: string;
  head: ResponseHead;
  data: D;
}

/** Discovery metadata reported by the engine instance that answered. */
export interface EngineInfo {
  protocolVersion: string;
  engineVersion: string;
  instanceId: string;
  capabilities: string[];
  scope: string;
}

// ---- Execute / Unblock messages (server -> worker) ----

export interface ExecuteMsgTaskRef {
  id: string;
  version: number;
  /** Origin containing the task state, when sent by a current engine. */
  origin?: string;
}

export interface ExecuteMsgData {
  task: ExecuteMsgTaskRef;
}

export interface ExecuteMsgHead {
  serverUrl: string;
}

export interface ExecuteMsg {
  kind: "execute";
  head: ExecuteMsgHead;
  data: ExecuteMsgData;
}

// ---- Promise request payloads ----

export interface PromiseGetData {
  id: string;
}

export interface PromiseSearchData {
  state?: string;
  tags?: Tags;
  limit?: number;
  cursor?: string;
  inventoryToken?: string;
}

export interface PromiseSearchResponseData {
  promises: DurablePromise[];
  cursor?: string;
  inventoryToken?: string;
  inventoryRevision?: number;
  inventoryCount?: number;
  inventoryComplete?: boolean;
}

export interface PromiseCreateData {
  id: string;
  timeoutAt: number;
  param?: Value;
  tags?: Tags;
}

export interface PromiseSettleData {
  id: string;
  state: "resolved" | "rejected" | "rejected_canceled";
  value?: Value;
}

export interface PromiseRegisterListenerData {
  awaited: string;
  address: string;
}

// ---- Task request payloads ----

export interface TaskAcquireData {
  id: string;
  version: number;
  pid: string;
  ttl: number;
  /** Function/version pairs this worker serves. Absent means no declaration. */
  declaration?: WorkerFunction[];
}

/** Worker announce is a wake hint; the engine keeps no worker roster. */
export interface WorkerAnnounceData {
  group: string;
  declaration?: WorkerFunction[];
}

/** Nested action for task.fulfill: a full RequestEnvelope wrapping a promise.settle. */
export interface TaskFulfillActionEnvelope {
  kind: string;
  head: RequestHead;
  data: PromiseSettleData;
}

export interface TaskFulfillData {
  id: string;
  version: number;
  /** Nested settle action: a full RequestEnvelope<PromiseSettleData>. */
  action: TaskFulfillActionEnvelope;
}

export interface TaskReleaseData {
  id: string;
  version: number;
  /** Commits one application retry charge when the engine supports it. */
  retry?: TaskRetryDecision;
}

export interface TaskHeartbeatData {
  pid: string;
  tasks: Array<{ id: string; version: number }>;
}

/** Heartbeat reply: cancellation notices for runs this worker holds. */
export interface TaskHeartbeatResponseData {
  status?: number;
  cancellations?: unknown[];
}

/** Nested action for task.suspend: a full RequestEnvelope wrapping awaiter/awaited. */
export interface TaskSuspendActionEnvelope {
  kind: string;
  head: RequestHead;
  data: { awaiter: string; awaited: string };
}

export interface TaskSuspendData {
  id: string;
  version: number;
  /** List of awaiter/awaited callback registrations, each as a full RequestEnvelope. */
  actions: TaskSuspendActionEnvelope[];
}

/**
 * The action field is a full RequestEnvelope<PromiseCreateData> serialized
 * as a JSON object. The server parses it as a nested request envelope.
 */
export interface TaskCreateActionEnvelope {
  kind: string;
  head: RequestHead;
  data: PromiseCreateData;
}

export interface TaskCreateData {
  pid: string;
  ttl: number;
  /** Nested promise.create action: a full RequestEnvelope<PromiseCreateData>. */
  action: TaskCreateActionEnvelope;
}

// ---- Schedule wire types ----

export interface Schedule {
  id: string;
  cron: string;
  promiseId: string;
  promiseTimeout: number;
  promiseParam: Value;
  promiseTags: Tags;
  createdAt: number;
  nextRunAt: number;
  lastRunAt?: number;
}

export interface ScheduleCreateData {
  id: string;
  cron: string;
  promiseId: string;
  promiseTimeout: number;
  promiseParam?: Value;
  promiseTags?: Tags;
}

export interface ScheduleGetData {
  id: string;
}

export interface ScheduleDeleteData {
  id: string;
}

export const OBJECT_STATE_CAPABILITY = "object.state.v1";

export const OBJECT_TURN_CAPABILITY = "object.turn.v1";

export const OBJECT_TURN_FIFO_CAPABILITY = "object.turn.fifo.v1";
export const OBJECT_INVOKE_CAPABILITY = "object.invoke.v1";
export const OBJECT_COORDINATION_CAPABILITY = "object.coordination.v1";

export type ActorAddress = { name: string; key: string; invocationId: string };
export interface ActorInstruction<T = unknown> {
  sequence: number;
  instructionId: string;
  instruction: T;
}
export interface ActorMessage {
  messageId: string;
  targetName: string;
  targetKey: string;
  payload: Value;
}
export type ActorRequest =
  | { name: string; action: "claim"; method: string; leaseMs: number }
  | { name: string; key: string; action: "inspect"; afterSequence?: number; limit?: number }
  | (ActorAddress & (
    | { action: "submit"; method: string; input: Value; maxAttempts?: number }
    | { action: "get" | "cancel" }
    | { action: "suspend"; turnToken?: string; waitId: string }
    | { action: "resume"; waitId: string; value?: Value }
    | { action: "steer"; turnToken?: string; instruction: Value }
    | { action: "enqueueinstruction"; turnToken?: string; instructionId: string; instruction: Value }
    | { action: "readsteering"; turnToken: string }
    | { action: "waitchild"; turnToken: string; targetName: string; targetKey: string; childInvocationId: string }
    | { action: "send"; turnToken?: string; messageId: string; targetName: string; targetKey: string; payload: Value }
    | { action: "renew"; turnToken: string; leaseMs: number }
    | { action: "fail"; turnToken: string; retryable: boolean }
    | { action: "checkpoint"; turnToken: string; checkpointIndex: number; state: Value; progress: Value; messages?: ActorMessage[]; ackSteeringThrough?: number }
    | { action: "complete"; turnToken: string; checkpointIndex: number; state: Value; result: Value; messages?: ActorMessage[]; ackSteeringThrough?: number }
  ));

export type ActorStatus = "queued" | "running" | "suspended" | "succeeded" | "failed" | "cancelled";
export interface ActorRecord extends ActorAddress {
  method: string;
  status: ActorStatus;
  sequence: number;
  attempt: number;
  maxAttempts: number;
  checkpointIndex: number;
  input: Value;
  progress?: Value;
  result?: Value;
  turnToken?: string;
  state?: Value;
  steering?: Value;
  instructions?: ActorInstruction<Value>[];
  child?: ActorAddress;
  waitId?: string;
  /** Only visible to a claimant. A lost lease before checkpoint redelivers this value. */
  resumeValue?: Value;
}

export interface ActorInspectionEntry extends Pick<ActorRecord,
  "invocationId" | "method" | "sequence" | "status" | "attempt" | "maxAttempts" | "checkpointIndex" | "waitId" | "child"> {
  pendingInstructions: number;
  leaseExpirations: number;
}

export interface ActorInspection {
  name: string;
  key: string;
  entries: ActorInspectionEntry[];
  nextSequence?: number;
}

export type ObjectTurnData = { name: string; key: string } & (
  | { action: "enqueue" | "poll"; leaseMs: number; waiterId: string }
  | { action: "withdraw"; waiterId: string }
  | { action: "acquire"; leaseMs: number }
  | { action: "renew"; leaseMs: number; turnToken: string }
  | { action: "release"; turnToken: string }
);

export interface ObjectTurnResponseData {
  granted: boolean;
  turnToken?: string;
  position?: number;
}

export interface ObjectGetData {
  name: string;
  key: string;
  commandId?: string;
}

export interface ObjectReceipt {
  version: number;
  fingerprint: string;
  result?: Value;
}

export interface ObjectGetResponseData {
  version: number;
  state?: Value;
  receipt?: ObjectReceipt;
}

export interface ObjectCommitData extends ObjectGetData {
  expectedVersion: number;
  state: Value;
  fingerprint?: string;
  result?: Value;
}

export interface ObjectTurnCommitData extends ObjectCommitData {
  turnToken: string;
}

export interface ObjectCommitResponseData {
  version: number;
  committed: boolean;
  duplicate: boolean;
  receipt?: ObjectReceipt;
}

// ---- Signal inbox wire types ----

/** Engine capability that exposes the durable signal inbox. */
export const SIGNAL_INBOX_CAPABILITY = "signal.inbox.v1";

/** Delivery state of one signal message identity. */
export type SignalReceiptState = "accepted" | "delivered" | "expired";

/** Retained dedupe record for one (inbox, signal, messageId) identity. */
export interface SignalReceipt {
  inbox: string;
  signal: string;
  messageId: string;
  sequence: number;
  state: SignalReceiptState;
  payloadHash: string;
  timeoutAt?: number;
  acceptedAt: number;
  deliveredAt?: number;
  deliveryCount: number;
  generation: number;
}

/** A consumed signal message: its receipt plus the payload Value. */
export interface SignalDelivery {
  receipt: SignalReceipt;
  payload: Value;
}

export interface SignalSendData {
  inbox: string;
  signal: string;
  messageId: string;
  payload?: Value;
  timeoutAt?: number;
  generation?: number;
  inboxCapacity?: number;
  signalCapacity?: number;
}

export interface SignalSendResponseData {
  receipt: SignalReceipt;
  duplicate: boolean;
  activeGeneration: number;
}

export interface SignalReceiveData {
  inbox: string;
  signal: string;
  taskId?: string;
  version?: number;
  generation?: number;
  cursor?: number;
  wait?: boolean;
}

export interface SignalReceiveResponseData {
  message: SignalDelivery | null;
  waiting: boolean;
  replay: boolean;
  activeGeneration: number;
  compacted?: boolean;
  /** Retained receipt when a compacted receive replays a removed payload. */
  receipt?: SignalReceipt;
}

export interface SignalBindData {
  inbox: string;
  generation: number;
  taskId: string;
}

export interface SignalBindResponseData {
  inbox: string;
  activeGeneration: number;
  taskId: string;
}

export interface SignalReceiptData {
  inbox: string;
  signal: string;
  messageId: string;
}

export interface SignalReceiptResponseData {
  receipt: SignalReceipt;
  activeGeneration: number;
}

export interface SignalCloseData {
  inbox: string;
}

export interface SignalCloseResponseData {
  inbox: string;
  state: string;
}

// ---- Unblock message (server -> client listener) ----

export interface UnblockMsgData {
  promise?: DurablePromise;
}

export interface UnblockMsg {
  kind: "unblock";
  head: { serverUrl: string };
  data: UnblockMsgData;
}

// ---- Task.create response ----

export interface TaskCreateResponse {
  task: Task;
  promise: DurablePromise;
  preload?: DurablePromise[];
}
