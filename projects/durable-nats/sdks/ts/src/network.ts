/**
 * Network abstraction and NATS implementation.
 *
 * Wire pattern (mirroring cmd/client.rs):
 *  1. Connect to NATS.
 *  2. For each request: serialize Envelope, publish to
 *     the bounded origin subject returned by `publishSubject`, with header
 *     `Workflow-Reply-To: <inbox>`.
 *  3. Await reply on the inbox with a 30-second timeout.
 *  4. Decode the ResponseEnvelope.
 */

import {
  connect,
  createInbox,
  headers as natsHeaders,
  type NatsConnection,
  type Subscription,
} from "@nats-io/transport-node";
import { createHash } from "node:crypto";
import { decodeTaskRetryDecision, VERSION } from "./wire.js";
import {
  KNOWN_ERROR_STATUSES,
  NetworkError,
  PayloadTooLargeError,
  RETRY_POLICY_MISMATCH_CODE,
  UnrecognizedReplyError,
  parseStatePayloadLimit,
} from "./errors.js";
import {
  assertErrorReplyData,
  assertReplyKind,
  assertSuccessReplyData,
} from "./reply.js";
import { inspectRetained, summarizePromise, type RunInspection } from "./inspection.js";
import type {
  RequestEnvelope,
  ResponseEnvelope,
  DurablePromise,
  Task,
  Schedule,
  Value,
  Tags,
  PromiseCreateData,
  PromiseSettleData,
  PromiseRegisterListenerData,
  TaskSuspendData,
  TaskFulfillData,
  TaskHeartbeatData,
  TaskCreateData,
  TaskReleaseData,
  ScheduleCreateData,
  UnblockMsg,
  TaskCreateResponse,
  RetryFailureClass,
} from "./wire.js";

export { discoverEngine } from "./engineDiscovery.js";

const REQUEST_TIMEOUT_MS = 30_000;
const te = new TextEncoder();
const td = new TextDecoder();

export interface NetworkOptions {
  /** NATS server URL, e.g. "nats://127.0.0.1:4222" */
  url: string;
}

export interface NetworkRequestOptions {
  /** Cancels the request and its transport listeners. */
  signal?: AbortSignal | undefined;
}

export interface NetworkSubscribeOptions {
  /** NATS queue group. Omit for the legacy fan-out subscription. */
  queueGroup?: string;
}

/**
 * Transport lifecycle signals a worker uses for readiness. A transport that
 * has no connection lifecycle omits these notifications.
 */
export type NetworkStatus =
  | { readonly type: "disconnect" }
  | { readonly type: "reconnect" }
  | { readonly type: "reconnecting" }
  | { readonly type: "close" };

export interface Network {
  /** Send a request envelope and await the response. */
  send<D, R>(
    env: RequestEnvelope<D>,
    options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>>;

  /**
   * Send through the NATS request path when the transport also has an HTTP
   * path. Transports that only support NATS omit this method.
   */
  sendViaNats?<D, R>(
    env: RequestEnvelope<D>,
    options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>>;

  /** Subscribe to a subject, invoking callback for each message. */
  subscribe(
    subject: string,
    cb: (raw: Uint8Array) => void,
    options?: NetworkSubscribeOptions,
  ): Promise<() => void>;

  /** Publish raw bytes to a subject. */
  publish(subject: string, data: Uint8Array): Promise<void>;

  /**
   * Current time in epoch milliseconds when the transport has a clock.
   * LocalNetwork exposes its controllable clock here so durable deadlines
   * are computed from the same time source that settles them.
   */
  now?(): number;

  /**
   * Receive transport lifecycle signals. Returns an unsubscribe function.
   * Transports without a connection lifecycle omit this method.
   */
  onStatus?(listener: (status: NetworkStatus) => void): () => void;

  close(): Promise<void>;
}

/** Test-only snapshot of transport-side resources. */
export interface NatsNetworkResourceCounts {
  readonly replySubscriptions: number;
  readonly subscriptions: number;
  readonly statusListeners: number;
  readonly statusLoops: number;
}

/** Test-only snapshot of the in-process backend's retained records. */
export interface LocalNetworkResourceCounts {
  readonly promises: number;
  readonly tasks: number;
  readonly schedules: number;
  readonly listenerAddresses: number;
  readonly listenerRegistrations: number;
  readonly callbackAddresses: number;
  readonly callbackRegistrations: number;
  readonly subscriptionSubjects: number;
  readonly subscriptions: number;
  readonly retainedPromisePayloads: number;
}

/**
 * Builds the publish subject for the given origin.
 * Mirrors stream.rs: ordinary origins retain base64; long ones use a digest.
 */
export function publishSubject(origin: string): string {
  const bytes = new TextEncoder().encode(origin);
  if (bytes.length > 1024) {
    return `workflow.requests.h1=${createHash("sha256").update(bytes).digest("base64url")}`;
  }
  let binary = "";
  for (const byte of bytes) {
    binary += String.fromCharCode(byte);
  }
  const b64 = btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=/g, "");
  return `workflow.requests.${b64}`;
}

export function workerSubject(group: string): string {
  if (new TextEncoder().encode(group).length > 1024 || group.startsWith("w1=")) {
    return `workers.w1=${createHash("sha256").update(group, "utf8").digest("base64url")}`;
  }
  return `workers.${group}`;
}

/** Versioned execute subject: the ordinary worker subject plus one token. */
export function versionedWorkerSubject(group: string, version: string): string {
  return `${workerSubject(group)}.${version}`;
}

/** Queue group for one versioned function registration. */
export function versionedQueueGroup(fn: string, version: string): string {
  return `${fn}.${version}`;
}

/** Generates a random 32-hex-char correlation ID (16 random bytes). */
export function newCorrId(): string {
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);
  return Array.from(bytes)
    .map((b) => b.toString(16).padStart(2, "0"))
    .join("");
}

export function decodeReply<R>(data: Uint8Array): ResponseEnvelope<R> {
  const text = td.decode(data);
  let resp: ResponseEnvelope<R>;
  try {
    resp = JSON.parse(text) as ResponseEnvelope<R>;
  } catch (err) {
    throw new UnrecognizedReplyError({
      transport: "nats",
      reason: "malformed_body",
      data: text,
      cause: err,
    });
  }
  if (typeof resp?.head?.status !== "number") {
    throw new UnrecognizedReplyError({
      transport: "nats",
      reason: "malformed_body",
      data: resp,
    });
  }
  return resp;
}

export class NatsNetwork implements Network {
  private readonly nc: NatsConnection;
  private readonly origin: string;
  private readonly statusListeners = new Set<(status: NetworkStatus) => void>();
  private statusLoop: Promise<void> | undefined;
  private replySubscriptions = 0;
  private subscriptions = 0;
  private statusLoopActive = false;

  private constructor(nc: NatsConnection, origin: string) {
    this.nc = nc;
    this.origin = origin;
  }

  static async connect(opts: NetworkOptions, origin: string): Promise<NatsNetwork> {
    const nc = await connect({ servers: opts.url }).catch((err) => {
      throw new NetworkError(`NATS connect to ${opts.url} failed`, err);
    });
    return new NatsNetwork(nc, origin);
  }

  async send<D, R>(
    env: RequestEnvelope<D>,
    options: NetworkRequestOptions = {},
  ): Promise<ResponseEnvelope<R>> {
    if (options.signal?.aborted) throw abortReason(options.signal);

    // Stamp corrId, version, origin into head before serializing.
    const ready: RequestEnvelope<D> = {
      ...env,
      head: {
        ...env.head,
        corrId: newCorrId(),
        version: VERSION,
        "workflow:origin": this.origin,
      },
    };

    const body = te.encode(JSON.stringify(ready));
    const subject = publishSubject(this.origin);

    // Create inbox for reply; matches the Go/Rust client pattern.
    const inbox = createInbox();
    const hdrs = natsHeaders();
    hdrs.set("Workflow-Reply-To", inbox);

    const maxPayload = this.nc.info?.max_payload;
    if (maxPayload !== undefined) {
      const size = body.length + te.encode(hdrs.toString()).length;
      if (size > maxPayload) {
        throw new PayloadTooLargeError({
          operation: env.kind,
          size,
          limit: maxPayload,
          kind: "transport",
        });
      }
    }

    let sub: Subscription;
    try {
      sub = this.nc.subscribe(inbox, { max: 1 });
      this.replySubscriptions++;
    } catch (err) {
      throw new NetworkError("NATS subscribe for reply failed", err);
    }

    let timer: ReturnType<typeof setTimeout> | undefined;
    let removeAbortListener: (() => void) | undefined;
    let replyMsg;
    try {
      this.nc.publish(subject, body, { headers: hdrs });
      const reply = (async () => {
        for await (const msg of sub) {
          return msg;
        }
        throw new NetworkError("subscription closed before reply");
      })();
      const timeout = new Promise<never>((_, reject) => {
        timer = setTimeout(
          () => reject(new NetworkError("reply timeout after 30s")),
          REQUEST_TIMEOUT_MS,
        );
      });
      const aborted = new Promise<never>((_, reject) => {
        const signal = options.signal;
        if (!signal) return;
        const onAbort = (): void => reject(abortReason(signal));
        signal.addEventListener("abort", onAbort, { once: true });
        removeAbortListener = () => signal.removeEventListener("abort", onAbort);
      });
      replyMsg = await Promise.race([reply, timeout, aborted]);
      if (replyMsg.data.length === 0 && replyMsg.headers?.code === 503) {
        throw new NetworkError("NATS request failed: no responders");
      }
    } catch (err) {
      if (options.signal?.aborted || isAbortError(err)) throw err;
      throw err instanceof NetworkError ? err : new NetworkError("NATS request failed", err);
    } finally {
      clearTimeout(timer);
      removeAbortListener?.();
      try {
        sub.unsubscribe();
      } catch {
        // The subscription may already have closed with the connection.
      }
      this.replySubscriptions--;
    }

    const resp = decodeReply<R>(replyMsg.data);
    const status = resp.head.status;
    const replyKind = typeof resp.kind === "string" ? resp.kind : "";

    if (status === 0) {
      throw Object.assign(
        new Error(`server error: status ${status}`),
        { response: resp },
      );
    }

    if (status >= 400) {
      if (!KNOWN_ERROR_STATUSES.has(status)) {
        throw new UnrecognizedReplyError({
          transport: "nats",
          reason: "status",
          status,
          kind: env.kind,
          replyKind,
          data: resp.data,
        });
      }
      assertReplyKind(env.kind, resp.kind, status, "nats");
      assertErrorReplyData(env.kind, status, resp.data, "nats");
      if (status === 400) {
        const parsed = parseStatePayloadLimit(resp.data);
        if (parsed !== undefined) {
          throw new PayloadTooLargeError({
            operation: env.kind,
            size: parsed.size,
            limit: parsed.limit,
            kind: "state",
          });
        }
      }
      throw Object.assign(
        new Error(`server error: status ${status}`),
        { response: resp },
      );
    }

    if (status === 200 || (status === 300 && env.kind === "task.suspend")) {
      assertReplyKind(env.kind, resp.kind, status, "nats");
      assertSuccessReplyData(env.kind, status, resp.data, "nats");
      return resp;
    }

    throw new UnrecognizedReplyError({
      transport: "nats",
      reason: "status",
      status,
      kind: env.kind,
      replyKind,
      data: resp.data,
    });

  }

  async subscribe(
    subject: string,
    cb: (raw: Uint8Array) => void,
    options: NetworkSubscribeOptions = {},
  ): Promise<() => void> {
    let sub: Subscription;
    try {
      sub = this.nc.subscribe(
        subject,
        options.queueGroup === undefined ? undefined : { queue: options.queueGroup },
      );
      this.subscriptions++;
    } catch (err) {
      throw new NetworkError(`NATS subscribe to ${subject} failed`, err);
    }
    const loop = (async () => {
      for await (const msg of sub) {
        cb(msg.data);
      }
    })();
    // Suppress unhandled rejection if the subscription ends normally.
    loop.catch(() => undefined);
    let active = true;
    return () => {
      if (!active) return;
      active = false;
      this.subscriptions--;
      sub.unsubscribe();
    };
  }

  onStatus(listener: (status: NetworkStatus) => void): () => void {
    this.statusListeners.add(listener);
    this.statusLoop ??= this.consumeStatus();
    return () => {
      this.statusListeners.delete(listener);
    };
  }

  private async consumeStatus(): Promise<void> {
    this.statusLoopActive = true;
    try {
      for await (const status of this.nc.status()) {
        const mapped = mapNatsStatus(status);
        if (mapped === undefined) continue;
        for (const listener of [...this.statusListeners]) {
          try {
            listener(mapped);
          } catch {
            // A readiness listener must not break the transport status loop.
          }
        }
        if (mapped.type === "close") return;
      }
    } catch {
      // The status iterator ends with the connection.
    } finally {
      this.statusLoopActive = false;
    }
  }

  /** @internal Counts for resource-bound tests; not part of the supported API. */
  resourceCountsForTest(): NatsNetworkResourceCounts {
    return {
      replySubscriptions: this.replySubscriptions,
      subscriptions: this.subscriptions,
      statusListeners: this.statusListeners.size,
      statusLoops: this.statusLoopActive ? 1 : 0,
    };
  }

  async publish(subject: string, data: Uint8Array): Promise<void> {
    try {
      this.nc.publish(subject, data);
      await this.nc.flush();
    } catch (err) {
      throw new NetworkError("NATS publish failed", err);
    }
  }

  async close(): Promise<void> {
    try {
      await this.nc.drain();
    } finally {
      this.statusListeners.clear();
      await this.statusLoop?.catch(() => undefined);
    }
  }
}

function mapNatsStatus(status: { readonly type: string }): NetworkStatus | undefined {
  switch (status.type) {
    case "disconnect":
      return { type: "disconnect" };
    case "reconnecting":
      return { type: "reconnecting" };
    case "reconnect":
      return { type: "reconnect" };
    case "close":
      return { type: "close" };
    default:
      return undefined;
  }
}

function isAbortError(error: unknown): boolean {
  return error instanceof Error && error.name === "AbortError";
}

function abortReason(signal: AbortSignal): unknown {
  if (signal.reason !== undefined) return signal.reason;
  const error = new Error("NATS request cancelled by caller");
  error.name = "AbortError";
  return error;
}

// ---------------------------------------------------------------------------
// LocalNetwork: in-memory backend for unit testing without a live server.
// Implements the server state machine: pending -> resolved/rejected, task
// acquire/release/suspend/fulfill/heartbeat, schedule create/get/delete.
// ---------------------------------------------------------------------------

interface StoredPromise {
  id: string;
  state: "pending" | "resolved" | "rejected" | "rejected_canceled" | "rejected_timedout";
  param: Value;
  value: Value;
  tags: Tags;
  timeoutAt: number;
  createdAt: number;
  settledAt: number | undefined;
  settlementSeq: number | undefined;
}

interface StoredTask {
  id: string;
  state: "pending" | "acquired" | "suspended" | "halted" | "fulfilled";
  version: number;
  resumes: string[];
  ttl: number | undefined;
  pid: string | undefined;
  leaseExpiresAt: number | undefined;
  attempt: number | undefined;
  attemptEnded: boolean;
  attemptCount: number | undefined;
  policyId: string | undefined;
  failureClass: RetryFailureClass | undefined;
  nextRetryAt: number | undefined;
}

interface StoredSchedule {
  id: string;
  cron: string;
  promiseId: string;
  promiseTimeout: number;
  promiseParam: Value;
  promiseTags: Tags;
  createdAt: number;
  nextRunAt: number;
  lastRunAt: number | undefined;
}

function toWirePromise(sp: StoredPromise): DurablePromise {
  return {
    id: sp.id,
    state: sp.state,
    param: sp.param,
    value: sp.value,
    tags: sp.tags,
    timeoutAt: sp.timeoutAt,
    createdAt: sp.createdAt,
    ...(sp.settledAt !== undefined ? { settledAt: sp.settledAt } : {}),
    ...(sp.settlementSeq !== undefined ? { settlementSeq: sp.settlementSeq } : {}),
  };
}

function toWireTask(st: StoredTask): Task {
  return {
    id: st.id,
    state: st.state,
    version: st.version,
    resumes: [...st.resumes],
    ...(st.ttl !== undefined ? { ttl: st.ttl } : {}),
    ...(st.pid !== undefined ? { pid: st.pid } : {}),
    ...(st.attempt !== undefined ? { attempt: st.attempt } : {}),
    ...(st.attemptCount !== undefined ? { attemptCount: st.attemptCount } : {}),
    ...(st.policyId !== undefined ? { policyId: st.policyId } : {}),
    ...(st.failureClass !== undefined ? { failureClass: st.failureClass } : {}),
    ...(st.nextRetryAt !== undefined ? { nextRetryAt: st.nextRetryAt } : {}),
  };
}

function beginAttempt(task: StoredTask): void {
  if (task.attempt === undefined) {
    task.attempt = 1;
  } else if (task.attemptEnded) {
    task.attempt += 1;
  }
  task.attemptEnded = false;
}

function toWireSchedule(ss: StoredSchedule): Schedule {
  return {
    id: ss.id,
    cron: ss.cron,
    promiseId: ss.promiseId,
    promiseTimeout: ss.promiseTimeout,
    promiseParam: ss.promiseParam,
    promiseTags: ss.promiseTags,
    createdAt: ss.createdAt,
    nextRunAt: ss.nextRunAt,
    ...(ss.lastRunAt !== undefined ? { lastRunAt: ss.lastRunAt } : {}),
  };
}

export const DEFAULT_LOCAL_PAYLOAD_LIMIT_BYTES = 1024 * 1024 - 256;

/**
 * What the in-process backend can prove. A false flag is a gap that a live
 * engine covers; it is never a silent success.
 */
export interface LocalNetworkCapabilities {
  /** Timer promises settle when the local clock reaches timeoutAt. */
  readonly durableTimers: boolean;
  /** task.heartbeat renews the lease deadline recorded for a matching task. */
  readonly taskHeartbeat: boolean;
  /** Promises expose an origin-scoped settlement sequence. */
  readonly promiseSettlementSequence: boolean;
  /** Task records and acquire responses expose the engine-style attempt count. */
  readonly taskAttempt: boolean;
  /** Task records and acquire responses expose a run-wide retry envelope. */
  readonly taskRetryAccounting: boolean;
  /** Stored schedules are dispatched when due. False: only schedule records are kept. */
  readonly scheduleExecution: boolean;
  /** engine.info discovery requests are answered. */
  readonly engineDiscovery: boolean;
  /** State writes are bounded by the configured payload limit. */
  readonly payloadLimit: boolean;
}

/**
 * Typed rejection for an operation the local backend does not implement.
 * The capability names the explicit gap; undefined means the operation is
 * unknown to this backend.
 */
export class LocalUnsupportedOperationError extends Error {
  readonly status = 400;

  constructor(
    readonly operation: string,
    readonly capability: keyof LocalNetworkCapabilities | undefined,
    detail?: string,
  ) {
    super(
      detail ??
        `local backend does not support ${operation}` +
          (capability === undefined ? "" : ` (capability ${capability}=false)`),
    );
    this.name = "LocalUnsupportedOperationError";
  }
}

/**
 * Controllable clock for LocalNetwork. Advancing it settles due durable
 * timers; no wall-clock sleep is involved.
 */
export class LocalClock {
  private currentMs: number;
  private readonly listeners = new Set<(now: number) => void | Promise<void>>();

  constructor(startMs: number = Date.now()) {
    if (!Number.isFinite(startMs)) {
      throw new RangeError("LocalClock start must be a finite epoch-ms value");
    }
    this.currentMs = Math.floor(startMs);
  }

  now = (): number => this.currentMs;

  async advanceBy(milliseconds: number): Promise<void> {
    if (!Number.isFinite(milliseconds)) {
      throw new RangeError("LocalClock advance must be finite");
    }
    this.currentMs += Math.floor(milliseconds);
    await this.emit();
  }

  async advanceTo(epochMs: number): Promise<void> {
    if (!Number.isFinite(epochMs)) {
      throw new RangeError("LocalClock target must be finite");
    }
    this.currentMs = Math.floor(epochMs);
    await this.emit();
  }

  /** @internal Used by LocalNetwork to settle timers when time moves. */
  onAdvance(listener: (now: number) => void | Promise<void>): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  private async emit(): Promise<void> {
    for (const listener of [...this.listeners]) {
      await listener(this.currentMs);
    }
  }
}

export interface LocalNetworkOptions {
  /**
   * Optional fixed clock function; defaults to Date.now. Supplying it also
   * disables wall-clock timer wakeups, so call runDueTimers() after moving
   * the external clock.
   */
  now?: () => number;
  /**
   * Controllable clock. Overrides `now` and disables wall-clock timer
   * wakeups; advance the clock to fire timers.
   */
  clock?: LocalClock;
  /**
   * Maximum serialized state bytes retained by this backend. Defaults to the
   * engine's 1 MiB broker payload minus KV overhead. Pass Infinity to disable.
   */
  payloadLimitBytes?: number;
  /**
   * Emulate the engine's run-wide retry envelope. Defaults to false so local
   * tests exercise the capability-absent fallback unless they opt in.
   */
  retryAccounting?: boolean;
}

const MUTATING_KINDS = new Set([
  "promise.create",
  "promise.settle",
  "promise.register_listener",
  "promise.register_callback",
  "task.acquire",
  "task.release",
  "task.fulfill",
  "task.suspend",
  "task.heartbeat",
  "task.create",
  "schedule.create",
  "schedule.delete",
]);

function clonePromise(sp: StoredPromise): StoredPromise {
  return {
    ...sp,
    param: { ...sp.param, headers: { ...sp.param.headers } },
    value: { ...sp.value, headers: { ...sp.value.headers } },
    tags: { ...sp.tags },
  };
}

function cloneTask(st: StoredTask): StoredTask {
  return { ...st, resumes: [...st.resumes] };
}

function cloneSchedule(ss: StoredSchedule): StoredSchedule {
  return {
    ...ss,
    promiseParam: { ...ss.promiseParam, headers: { ...ss.promiseParam.headers } },
    promiseTags: { ...ss.promiseTags },
  };
}

/**
 * In-process Network implementation that stores promises/tasks/schedules in
 * JavaScript Maps. Suitable for unit tests that do not require a live server.
 */
export class LocalNetwork implements Network {
  private promises: Map<string, StoredPromise> = new Map();
  private tasks: Map<string, StoredTask> = new Map();
  private schedules: Map<string, StoredSchedule> = new Map();
  private lastSettlementSeq = 0;
  /** Listener subjects: promiseId -> address[] */
  private listeners: Map<string, string[]> = new Map();
  /** Callback awaiter lists: awaitedId -> awaiterIds[] */
  private callbacks: Map<string, string[]> = new Map();
  /** Subject -> subscriber callbacks (for subscribe/publish) */
  private subscriptions: Map<string, Array<(raw: Uint8Array) => void>> = new Map();

  private readonly clockNow: () => number;
  private readonly autoTimers: boolean;
  private readonly payloadLimitBytes: number;
  private readonly unsubscribeClock: (() => void) | undefined;
  private timerHandle: ReturnType<typeof setTimeout> | undefined;
  private readonly te = new TextEncoder();

  readonly capabilities: LocalNetworkCapabilities;

  constructor(opts: LocalNetworkOptions = {}) {
    this.clockNow = opts.clock?.now ?? opts.now ?? (() => Date.now());
    this.autoTimers = opts.clock === undefined && opts.now === undefined;
    const limit = opts.payloadLimitBytes ?? DEFAULT_LOCAL_PAYLOAD_LIMIT_BYTES;
    if (Number.isNaN(limit) || limit < 0) {
      throw new RangeError("payloadLimitBytes must be non-negative or Infinity");
    }
    this.payloadLimitBytes = limit;
    this.capabilities = Object.freeze({
      durableTimers: true,
      taskHeartbeat: true,
      promiseSettlementSequence: true,
      taskAttempt: true,
      taskRetryAccounting: opts.retryAccounting === true,
      scheduleExecution: false,
      engineDiscovery: false,
      payloadLimit: Number.isFinite(limit),
    });
    if (opts.clock) {
      this.unsubscribeClock = opts.clock.onAdvance(async (now) => {
        await this.settleDueTimers(now);
        this.armTimer();
      });
    }
  }

  /** Current time from the clock that also settles local durable timers. */
  now(): number {
    return this.clockNow();
  }

  /** Settle every timer that is due under the current clock. */
  async runDueTimers(): Promise<void> {
    this.expireDueTaskLeases(this.clockNow());
    await this.settleDueTimers(this.clockNow());
    this.armTimer();
  }

  /** @internal Lease deadline recorded by the local heartbeat model. */
  taskLeaseExpiresAtForTest(id: string): number | undefined {
    return this.tasks.get(id)?.leaseExpiresAt;
  }

  /** @internal Counts for resource-bound tests; not part of the supported API. */
  resourceCountsForTest(): LocalNetworkResourceCounts {
    let listenerRegistrations = 0;
    for (const addresses of this.listeners.values()) listenerRegistrations += addresses.length;
    let callbackRegistrations = 0;
    for (const awaiters of this.callbacks.values()) callbackRegistrations += awaiters.length;
    let subscriptions = 0;
    for (const callbacks of this.subscriptions.values()) subscriptions += callbacks.length;
    let retainedPromisePayloads = 0;
    for (const promise of this.promises.values()) {
      if (Object.keys(promise.param).length > 0 || Object.keys(promise.value).length > 0) {
        retainedPromisePayloads++;
      }
    }
    return {
      promises: this.promises.size,
      tasks: this.tasks.size,
      schedules: this.schedules.size,
      listenerAddresses: this.listeners.size,
      listenerRegistrations,
      callbackAddresses: this.callbacks.size,
      callbackRegistrations,
      subscriptionSubjects: this.subscriptions.size,
      subscriptions,
      retainedPromisePayloads,
    };
  }

  // ---- Network interface ----

  /** Read-only run explanation backed by the same retained records as the engine. */
  inspect(id: string): RunInspection | undefined {
    return inspectRetained({
      rootId: id,
      observedAt: this.clockNow(),
      source: {
        get: (promiseId) => {
          const stored = this.promises.get(promiseId);
          return stored ? toWirePromise(stored) : undefined;
        },
        callbacks: this.callbacks,
        taskState: (taskId) => this.tasks.get(taskId)?.state,
      },
      summarize: summarizePromise,
    });
  }

  async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    if (MUTATING_KINDS.has(env.kind)) {
      const probe = this.forkForProbe();
      await probe.dispatch(env);
      const size = probe.stateSize();
      if (size > this.payloadLimitBytes) {
        throw new PayloadTooLargeError({
          operation: env.kind,
          size,
          limit: this.payloadLimitBytes,
          kind: "state",
        });
      }
    }
    if (this.autoTimers) {
      await this.settleDueTimers(this.clockNow());
    }
    const response = await this.dispatch<D, R>(env);
    if (this.autoTimers) this.armTimer();
    return response;
  }

  private async dispatch<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    const now = this.clockNow();
    // eslint-disable-next-line @typescript-eslint/no-explicit-any -- dispatch on kind
    const data = env.data as any;

    switch (env.kind) {
      case "promise.get": {
        const id = (data as { id: string }).id;
        const sp = this.promises.get(id);
        if (!sp) {
          throw this.statusError(404, "not found");
        }
        return this.ok<R>("promise.get", { promise: toWirePromise(sp) } as unknown as R);
      }

      case "promise.search": {
        const req = data as {
          state?: string;
          tags?: Tags;
          limit?: number;
          cursor?: string;
          inventoryToken?: string;
        };
        const limit = Math.min(req.limit ?? 100, 1000);
        const allIds = [...this.promises.values()]
          .filter((sp) => req.state === undefined || sp.state === req.state)
          .filter((sp) => Object.entries(req.tags ?? {}).every(([k, v]) => sp.tags[k] === v))
          .map((sp) => sp.id)
          .sort();
        const ids = allIds.filter((id) => req.cursor === undefined || id > req.cursor);
        const page = ids.slice(0, limit);
        const cursor = page.length < ids.length ? page[page.length - 1] : undefined;
        return this.ok<R>("promise.search", {
          promises: page.map((id) => toWirePromise(this.promises.get(id)!)),
          ...(cursor !== undefined ? { cursor } : {}),
          inventoryToken: "local-v1",
          inventoryRevision: 0,
          inventoryCount: allIds.length,
          inventoryComplete: cursor === undefined,
        } as unknown as R);
      }

      case "promise.create": {
        const req = data as PromiseCreateData;
        if (this.tagsTimerTargeted(req.tags ?? {})) {
          throw this.statusError(400, "bad request");
        }
        return this.ok<R>("promise.create", { promise: this.applyPromiseCreate(req, now) } as unknown as R);
      }

      case "promise.settle": {
        const req = data as PromiseSettleData;
        const sp = this.promises.get(req.id);
        if (!sp) {
          throw this.statusError(404, "not found");
        }
        if (sp.state !== "pending") {
          // Idempotent: return current state.
          return this.ok<R>("promise.settle", { promise: toWirePromise(sp) } as unknown as R);
        }
        this.settlePromise(sp.id, req.state, req.value ?? {}, now);
        const updated = this.promises.get(sp.id)!;
        return this.ok<R>("promise.settle", { promise: toWirePromise(updated) } as unknown as R);
      }

      case "promise.register_listener": {
        const req = data as PromiseRegisterListenerData;
        const sp = this.promises.get(req.awaited);
        if (!sp) {
          throw this.statusError(404, "not found");
        }
        if (!this.isExternal(sp)) {
          throw this.statusError(422, "awaited promise is not external");
        }
        if (sp.state === "pending") {
          const addrs = this.listeners.get(req.awaited) ?? [];
          // Match the engine's address deduplication so repeated waits for one
          // pending promise cannot grow the listener list.
          if (!addrs.includes(req.address)) addrs.push(req.address);
          this.listeners.set(req.awaited, addrs);
        } else {
          // Already settled: fire listener immediately.
          this.sendUnblock(sp.id, req.address);
        }
        return this.ok<R>("promise.register_listener", { promise: toWirePromise(sp) } as unknown as R);
      }

      case "promise.register_callback": {
        const req = data as { awaiter: string; awaited: string };
        const awaitedSp = this.promises.get(req.awaited);
        if (!awaitedSp) {
          throw this.statusError(404, "awaited not found");
        }
        const awaiterSp = this.promises.get(req.awaiter);
        if (!awaiterSp) {
          throw this.statusError(422, "awaiter not found");
        }
        if (!this.hasTarget(awaiterSp)) {
          throw this.statusError(422, "awaiter has no target");
        }
        if (!this.isExternal(awaitedSp)) {
          throw this.statusError(422, "awaited promise is not external");
        }

        if (awaitedSp.state === "pending") {
          if (awaiterSp.state === "pending") {
            const list = this.callbacks.get(req.awaited) ?? [];
            if (!list.includes(req.awaiter)) {
              list.push(req.awaiter);
            }
            this.callbacks.set(req.awaited, list);
          }
          return this.ok<R>("promise.register_callback", { promise: toWirePromise(awaitedSp) } as unknown as R);
        }

        // Awaited already settled: fire EnqueueResume immediately. If the
        // awaiter task is suspended, transition it to pending and re-dispatch.
        const st = this.tasks.get(req.awaiter);
        if (st) {
          st.resumes.push(req.awaited);
          if (st.state === "suspended") {
            st.state = "pending";
            this.notifyWorkerExecute(req.awaiter, st.version);
          }
        }
        return this.ok<R>("promise.register_callback", { promise: toWirePromise(awaitedSp) } as unknown as R);
      }

      case "task.acquire": {
        const req = data as { id: string; version: number; pid: string; ttl: number };
        let st = this.tasks.get(req.id);
        if (!st) {
          const sp = this.promises.get(req.id);
          if (sp && sp.state === "pending" && sp.timeoutAt > now && this.hasTarget(sp)) {
            st = {
              id: sp.id,
              state: "pending",
              version: 0,
              resumes: [],
              ttl: undefined,
              pid: undefined,
              leaseExpiresAt: undefined,
              attempt: undefined,
              attemptEnded: false,
              attemptCount: undefined,
              policyId: undefined,
              failureClass: undefined,
              nextRetryAt: undefined,
            };
            this.tasks.set(st.id, st);
          }
        }
        if (!st) {
          throw this.statusError(404, "not found");
        }
        if (st.state === "acquired" && st.leaseExpiresAt !== undefined && st.leaseExpiresAt <= now) {
          st.state = "pending";
          st.ttl = undefined;
          st.pid = undefined;
          st.leaseExpiresAt = undefined;
          st.attemptEnded = true;
        }
        if (!this.isTaskPromiseLive(req.id, now)) {
          throw this.statusError(409, "conflict");
        }
        if (st.state !== "pending" || st.version !== req.version) {
          throw this.statusError(409, "conflict");
        }
        st.state = "acquired";
        st.version += 1;
        st.resumes = [];
        st.ttl = req.ttl;
        st.pid = req.pid;
        st.leaseExpiresAt = now + req.ttl;
        beginAttempt(st);
        const sp2 = this.promises.get(req.id)!;
        return this.ok<R>("task.acquire", {
          task: toWireTask(st),
          promise: toWirePromise(sp2),
          preload: [],
        } as unknown as R);
      }

      case "task.release": {
        const req = data as TaskReleaseData;
        const st = this.tasks.get(req.id);
        if (!st) {
          throw this.statusError(404, "not found");
        }
        if (!this.isTaskPromiseLive(req.id, now)) {
          throw this.statusError(409, "conflict");
        }
        if (st.state !== "acquired" || st.version !== req.version) {
          throw this.statusError(409, "conflict");
        }
        let decision: ReturnType<typeof decodeTaskRetryDecision>;
        try {
          decision = this.capabilities.taskRetryAccounting
            ? decodeTaskRetryDecision(req.retry)
            : undefined;
        } catch {
          throw this.statusError(400, "invalid retry decision");
        }
        if (decision !== undefined) {
          if (st.policyId !== undefined) {
            if (st.policyId !== decision.policyId) {
              const error = this.statusError(409, "retry policy mismatch");
              Object.assign(error, {
                response: {
                  data: {
                    code: RETRY_POLICY_MISMATCH_CODE,
                    expectedPolicyId: st.policyId,
                    providedPolicyId: decision.policyId,
                  },
                },
              });
              throw error;
            }
          }
          st.attemptCount = (st.attemptCount ?? 0) + 1;
          st.policyId = decision.policyId;
          st.failureClass = decision.failureClass;
          st.nextRetryAt = now + decision.retryAfter;
        }
        st.state = "pending";
        st.ttl = undefined;
        st.pid = undefined;
        st.leaseExpiresAt = undefined;
        st.attemptEnded = true;
        // Re-dispatch the execute message so the worker picks the task up
        // again. Mirrors the real server's behavior where task.release puts
        // the task back into the consumer's queue.
        this.notifyWorkerExecute(req.id, st.version);
        return this.ok<R>("task.release", {} as unknown as R);
      }

      case "task.fulfill": {
        const req = data as TaskFulfillData;
        const st = this.tasks.get(req.id);
        if (!st) {
          throw this.statusError(404, "not found");
        }
        if (!this.isTaskPromiseLive(req.id, now)) {
          throw this.statusError(409, "conflict");
        }
        if (st.state !== "acquired" || st.version !== req.version) {
          throw this.statusError(409, "conflict");
        }
        const action = req.action.data;
        if (!this.promises.has(action.id)) {
          throw this.statusError(409, "conflict");
        }
        st.state = "fulfilled";
        st.ttl = undefined;
        st.pid = undefined;
        st.resumes = [];
        st.leaseExpiresAt = undefined;
        if (this.promises.get(action.id)!.state === "pending") {
          this.settlePromise(action.id, action.state, action.value ?? {}, now);
        }
        const settled = this.promises.get(action.id)!;
        return this.ok<R>("task.fulfill", { promise: toWirePromise(settled) } as unknown as R);
      }

      case "task.suspend": {
        const req = data as TaskSuspendData;
        const st = this.tasks.get(req.id);
        if (!st) {
          throw this.statusError(404, "not found");
        }
        if (!this.isTaskPromiseLive(req.id, now)) {
          throw this.statusError(409, "conflict");
        }
        if (st.state !== "acquired" || st.version !== req.version) {
          throw this.statusError(409, "conflict");
        }

        const awaitedIds = req.actions.map((a) => a.data.awaited);
        if (new Set(awaitedIds).size !== awaitedIds.length) {
          throw this.statusError(400, "awaited promise ids must be distinct");
        }
        for (const awaited of awaitedIds) {
          const ap = this.promises.get(awaited);
          if (!ap) {
            throw this.statusError(422, "awaited promise not found");
          }
          if (!this.isExternal(ap)) {
            throw this.statusError(422, "awaited promise is not external");
          }
        }

        // Check if should resume immediately.
        // Each action is a full request envelope; data holds awaiter/awaited.
        const anySettled = req.actions.some((a) => {
          const ap = this.promises.get(a.data.awaited);
          return ap && ap.state !== "pending";
        });
        // Per spec, only the awaited promises named in this call decide an
        // immediate resume; stale buffered resumes are dropped by suspension.
        if (anySettled) {
          st.resumes = [];
          // status 300 = should resume immediately.
          return this.okWithStatus<R>(300, "task.suspend", { preload: [] } as unknown as R);
        }

        // Register callbacks. Dedup so a redelivered suspend cannot register
        // the same (awaiter, awaited) pair twice, which would double resumes.
        for (const action of req.actions) {
          const list = this.callbacks.get(action.data.awaited) ?? [];
          if (!list.includes(action.data.awaiter)) {
            list.push(action.data.awaiter);
          }
          this.callbacks.set(action.data.awaited, list);
        }
        st.state = "suspended";
        st.ttl = undefined;
        st.pid = undefined;
        st.resumes = [];
        st.leaseExpiresAt = undefined;
        return this.ok<R>("task.suspend", {} as unknown as R);
      }

      case "task.heartbeat": {
        const req = data as TaskHeartbeatData;
        for (const item of req.tasks) {
          const st = this.tasks.get(item.id);
          if (st === undefined) continue;
          if (st.state !== "acquired") continue;
          if (st.version !== item.version) continue;
          if (st.ttl === undefined) continue;
          st.leaseExpiresAt = now + st.ttl;
        }
        return this.ok<R>("task.heartbeat", {} as unknown as R);
      }

      case "worker.announce":
        // The local backend never parks a task, so there is nothing to wake.
        return this.ok<R>("worker.announce", {} as unknown as R);

      case "run.inspect": {
        const req = data as { id: string };
        const inspection = this.inspect(req.id);
        if (!inspection) {
          throw this.statusError(404, "not found");
        }
        return this.ok<R>("run.inspect", inspection as unknown as R);
      }

      case "task.create": {
        const req = data as TaskCreateData;
        // The action is a full request envelope; extract the promise.create data.
        const actionData: PromiseCreateData = req.action.data;
        const actionTarget = actionData.tags?.["workflow:target"];
        if (!actionTarget || actionTarget.length === 0 || this.tagsTimerTargeted(actionData.tags ?? {})) {
          throw this.statusError(400, "bad request");
        }

        const spWire = this.applyPromiseCreate(actionData, now);
        const spStored = this.promises.get(spWire.id)!;

        // Target check applies before looking at the task, so a targetless
        // existing promise returns 422 even if a task also exists.
        if (!this.hasTarget(spStored)) {
          throw this.statusError(422, "promise has no target");
        }

        if (spStored.state !== "pending") {
          // Already settled; return fulfilled task.
          let st = this.tasks.get(spWire.id);
          if (!st) {
            st = {
              id: spWire.id,
              state: "fulfilled",
              version: 0,
              resumes: [],
              ttl: undefined,
              pid: undefined,
              leaseExpiresAt: undefined,
              attempt: undefined,
              attemptEnded: false,
              attemptCount: undefined,
              policyId: undefined,
              failureClass: undefined,
              nextRetryAt: undefined,
            };
            this.tasks.set(spWire.id, st);
          }
          return this.ok<R>("task.create", {
            task: toWireTask(st),
            promise: toWirePromise(spStored),
            preload: [],
          } as unknown as R);
        }

        // Create or re-acquire pending task.
        let st = this.tasks.get(spWire.id);
        if (!st) {
          st = {
            id: spWire.id,
            state: "acquired",
            version: 1,
            resumes: [],
            ttl: req.ttl,
            pid: req.pid,
            leaseExpiresAt: now + req.ttl,
            attempt: 1,
            attemptEnded: false,
            attemptCount: undefined,
            policyId: undefined,
            failureClass: undefined,
            nextRetryAt: undefined,
          };
          this.tasks.set(spWire.id, st);
        } else if (st.state === "pending") {
          st.state = "acquired";
          st.version += 1;
          st.resumes = [];
          st.ttl = req.ttl;
          st.pid = req.pid;
          st.leaseExpiresAt = now + req.ttl;
          beginAttempt(st);
        } else if (st.state === "acquired" || st.state === "suspended" || st.state === "halted") {
          throw this.statusError(409, "task already exists in conflicting state");
        }

        return this.ok<R>("task.create", {
          task: toWireTask(st),
          promise: toWirePromise(spStored),
          preload: [],
        } as unknown as R);
      }

      case "schedule.create": {
        const req = data as ScheduleCreateData;
        if (this.tagsTimerTargeted(req.promiseTags ?? {})) {
          throw this.statusError(400, "bad request");
        }
        let ss = this.schedules.get(req.id);
        if (!ss) {
          ss = {
            id: req.id,
            cron: req.cron,
            promiseId: req.promiseId,
            promiseTimeout: req.promiseTimeout,
            promiseParam: req.promiseParam ?? {},
            promiseTags: req.promiseTags ?? {},
            createdAt: now,
            nextRunAt: now,
            lastRunAt: undefined,
          };
          this.schedules.set(req.id, ss);
        }
        return this.ok<R>("schedule.create", { schedule: toWireSchedule(ss) } as unknown as R);
      }

      case "schedule.get": {
        const req = data as { id: string };
        const ss = this.schedules.get(req.id);
        if (!ss) {
          throw this.statusError(404, "not found");
        }
        return this.ok<R>("schedule.get", { schedule: toWireSchedule(ss) } as unknown as R);
      }

      case "schedule.delete": {
        const req = data as { id: string };
        if (!this.schedules.has(req.id)) {
          throw this.statusError(404, "not found");
        }
        this.schedules.delete(req.id);
        return this.ok<R>("schedule.delete", {} as unknown as R);
      }

      default:
        if (env.kind === "engine.info") {
          throw new LocalUnsupportedOperationError(env.kind, "engineDiscovery");
        }
        throw new LocalUnsupportedOperationError(env.kind, undefined);
    }
  }

  async subscribe(
    subject: string,
    cb: (raw: Uint8Array) => void,
    _options: NetworkSubscribeOptions = {},
  ): Promise<() => void> {
    const subs = this.subscriptions.get(subject) ?? [];
    subs.push(cb);
    this.subscriptions.set(subject, subs);
    return () => {
      const current = this.subscriptions.get(subject) ?? [];
      const filtered = current.filter((s) => s !== cb);
      if (filtered.length === 0) {
        this.subscriptions.delete(subject);
      } else {
        this.subscriptions.set(subject, filtered);
      }
    };
  }

  async publish(subject: string, data: Uint8Array): Promise<void> {
    const subs = this.subscriptions.get(subject) ?? [];
    for (const sub of subs) {
      sub(data);
    }
  }

  async close(): Promise<void> {
    if (this.timerHandle !== undefined) {
      clearTimeout(this.timerHandle);
      this.timerHandle = undefined;
    }
    this.unsubscribeClock?.();
    this.promises.clear();
    this.tasks.clear();
    this.schedules.clear();
    this.listeners.clear();
    this.callbacks.clear();
    this.subscriptions.clear();
    this.lastSettlementSeq = 0;
  }

  // ---- Internal helpers ----

  /**
   * Runs a mutation against a detached copy of the durable state. The real
   * backend only commits after the projected state fits the payload limit,
   * so a rejected write leaves no record and emits no subscription traffic.
   */
  private forkForProbe(): LocalNetwork {
    const probe = new LocalNetwork({
      now: this.clockNow,
      payloadLimitBytes: Number.POSITIVE_INFINITY,
    });
    probe.promises = new Map(
      [...this.promises].map(([id, sp]) => [id, clonePromise(sp)]),
    );
    probe.tasks = new Map(
      [...this.tasks].map(([id, st]) => [id, cloneTask(st)]),
    );
    probe.schedules = new Map(
      [...this.schedules].map(([id, ss]) => [id, cloneSchedule(ss)]),
    );
    probe.lastSettlementSeq = this.lastSettlementSeq;
    probe.listeners = new Map(
      [...this.listeners].map(([id, addrs]) => [id, [...addrs]]),
    );
    probe.callbacks = new Map(
      [...this.callbacks].map(([id, awaiters]) => [id, [...awaiters]]),
    );
    return probe;
  }

  private stateSize(): number {
    const state = {
      promises: [...this.promises.values()],
      tasks: [...this.tasks.values()],
      schedules: [...this.schedules.values()],
      lastSettlementSeq: this.lastSettlementSeq,
      listeners: [...this.listeners.entries()],
      callbacks: [...this.callbacks.entries()],
    };
    return this.te.encode(JSON.stringify(state)).length;
  }

  /**
   * Settles expired timers the way the engine does: timer promises resolve,
   * ordinary promises reject with rejected_timedout, and settlement is
   * backdated to the deadline.
   */
  private async settleDueTimers(now: number): Promise<void> {
    const due: Array<{ id: string; timeoutAt: number }> = [];
    for (const sp of this.promises.values()) {
      if (sp.state !== "pending") continue;
      if (sp.timeoutAt <= now) due.push({ id: sp.id, timeoutAt: sp.timeoutAt });
    }
    due.sort((a, b) => a.timeoutAt - b.timeoutAt || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
    for (const { id } of due) {
      const sp = this.promises.get(id);
      if (!sp || sp.state !== "pending" || sp.timeoutAt > now) continue;
      const state = this.isTimer(sp) ? "resolved" : "rejected_timedout";
      this.settlePromise(id, state, {}, sp.timeoutAt);
      await new Promise<void>((resolve) => setImmediate(resolve));
    }
  }

  /** Arms the single wall-clock wakeup used when no controllable clock is set. */
  private armTimer(): void {
    if (!this.autoTimers) return;
    if (this.timerHandle !== undefined) {
      clearTimeout(this.timerHandle);
      this.timerHandle = undefined;
    }
    const now = this.clockNow();
    let earliest: number | undefined;
    for (const sp of this.promises.values()) {
      if (sp.state !== "pending" || !this.isTimer(sp)) continue;
      if (sp.timeoutAt <= now) {
        earliest = now;
        break;
      }
      if (earliest === undefined || sp.timeoutAt < earliest) earliest = sp.timeoutAt;
    }
    if (earliest === undefined) return;
    const delay = Math.min(Math.max(earliest - now, 0), 2_147_483_647);
    this.timerHandle = setTimeout(() => {
      this.timerHandle = undefined;
      void this.settleDueTimers(this.clockNow())
        .then(() => this.armTimer())
        .catch(() => undefined);
    }, delay);
    this.timerHandle.unref?.();
  }

  private applyPromiseCreate(req: PromiseCreateData, now: number): DurablePromise {
    const existing = this.promises.get(req.id);
    if (existing) {
      return toWirePromise(existing);
    }
    const timeoutAt = req.timeoutAt;
    const isTimer = req.tags?.["workflow:timer"] === "true";
    const pending = now < timeoutAt;
    const state: StoredPromise["state"] = pending
      ? "pending"
      : isTimer
        ? "resolved"
        : "rejected_timedout";
    const sp: StoredPromise = {
      id: req.id,
      state,
      param: req.param ?? {},
      value: {},
      tags: req.tags ?? {},
      timeoutAt,
      createdAt: now,
      settledAt: state === "pending" ? undefined : timeoutAt,
      settlementSeq: state === "pending" ? undefined : this.nextSettlementSeq(),
    };
    this.promises.set(req.id, sp);
    return toWirePromise(sp);
  }

  private nextSettlementSeq(): number {
    this.lastSettlementSeq += 1;
    return this.lastSettlementSeq;
  }

  private expireDueTaskLeases(now: number): void {
    for (const st of this.tasks.values()) {
      if (st.state !== "acquired" || st.leaseExpiresAt === undefined || st.leaseExpiresAt > now) {
        continue;
      }
      st.state = "pending";
      st.ttl = undefined;
      st.pid = undefined;
      st.leaseExpiresAt = undefined;
      st.attemptEnded = true;
      this.notifyWorkerExecute(st.id, st.version);
    }
  }

  /** Mirrors StoredPromise::has_target (store.rs): non-empty workflow:target tag. */
  private hasTarget(sp: StoredPromise): boolean {
    const target = sp.tags["workflow:target"];
    return !!target && target.length > 0;
  }

  /** Mirrors StoredPromise::is_timer (store.rs): workflow:timer tag == "true". */
  private isTimer(sp: StoredPromise): boolean {
    return sp.tags["workflow:timer"] === "true";
  }

  /**
   * Mirrors StoredPromise::is_external (store.rs): a promise is external when
   * it has a non-empty workflow:target tag, or is tagged workflow:timer ==
   * "true", or is tagged workflow:external == "true", or is tagged
   * workflow:scope == "global".
   */
  private isExternal(sp: StoredPromise): boolean {
    return (
      this.hasTarget(sp) ||
      this.isTimer(sp) ||
      sp.tags["workflow:external"] === "true" ||
      sp.tags["workflow:scope"] === "global"
    );
  }

  /**
   * Mirrors the server's `tags_timer_targeted` (protocol.rs): true when tags
   * carry both `workflow:timer == "true"` and a non-empty `workflow:target`.
   * A timer is never targeted; rejected at creation in promise.create,
   * task.create, and schedule.create.
   */
  private tagsTimerTargeted(tags: Tags): boolean {
    const isTimer = tags["workflow:timer"] === "true";
    const target = tags["workflow:target"];
    const hasTarget = !!target && target.length > 0;
    return isTimer && hasTarget;
  }

  /**
   * True when the task's own backing promise (same id) is pending and has not
   * timed out. Mirrors the server's promise_ok check gating task.acquire,
   * task.release, task.suspend, and task.fulfill (tasks.rs).
   */
  private isTaskPromiseLive(id: string, now: number): boolean {
    const sp = this.promises.get(id);
    return !!sp && sp.state === "pending" && sp.timeoutAt > now;
  }

  private settlePromise(
    id: string,
    state: "resolved" | "rejected" | "rejected_canceled" | "rejected_timedout",
    value: Value,
    now: number,
  ): void {
    const sp = this.promises.get(id);
    if (!sp || sp.state !== "pending") {
      return;
    }
    if (sp.settlementSeq === undefined) {
      sp.settlementSeq = this.nextSettlementSeq();
    }
    sp.state = state;
    sp.value = value;
    sp.settledAt = now;

    // Fulfill the task with the same id, regardless of whether the promise
    // carries a workflow:target tag (mirrors promises.rs settle_promise).
    const ownTask = this.tasks.get(id);
    if (ownTask && ownTask.state !== "fulfilled") {
      ownTask.state = "fulfilled";
      ownTask.ttl = undefined;
      ownTask.pid = undefined;
      ownTask.leaseExpiresAt = undefined;
    }

    // Wake awaiter tasks registered via callbacks.
    const awaiterIds = this.callbacks.get(id) ?? [];
    for (const awaiterId of awaiterIds) {
      const st = this.tasks.get(awaiterId);
      if (st) {
        st.resumes.push(id);
        if (st.state === "suspended") {
          st.state = "pending";
          // Notify any subscriber on the worker subject.
          this.notifyWorkerExecute(awaiterId, st.version);
        }
      }
    }
    this.callbacks.delete(id);

    // Fire listener unblock messages.
    const addrs = this.listeners.get(id) ?? [];
    for (const addr of addrs) {
      this.sendUnblock(id, addr);
    }
    this.listeners.delete(id);
  }

  private sendUnblock(promiseId: string, address: string): void {
    const sp = this.promises.get(promiseId);
    if (!sp) return;
    const msg: UnblockMsg = {
      kind: "unblock",
      head: { serverUrl: "" },
      data: { promise: toWirePromise(sp) },
    };
    const raw = this.te.encode(JSON.stringify(msg));
    const subs = this.subscriptions.get(address) ?? [];
    for (const sub of subs) {
      sub(raw);
    }
  }

  private notifyWorkerExecute(taskId: string, _version: number): void {
    // The task was suspended; it is now pending. If a worker is subscribed
    // to the workers.<group> subject (via the promise's workflow:target tag),
    // send it an execute message. We look up the target from the promise tags.
    const sp = this.promises.get(taskId);
    if (!sp) return;
    const rawTarget = sp.tags["workflow:target"];
    if (!rawTarget) return;
    // Strip nats:// prefix if present; local subscriptions use plain subjects.
    const target = rawTarget.startsWith("nats://") ? rawTarget.slice(7) : rawTarget;

    const st = this.tasks.get(taskId);
    if (!st) return;

    const executeMsg = {
      kind: "execute",
      head: { serverUrl: "" },
      data: { task: { id: taskId, version: st.version } },
    };
    const raw = this.te.encode(JSON.stringify(executeMsg));
    const subs = this.subscriptions.get(target) ?? [];
    for (const sub of subs) {
      sub(raw);
    }
  }

  private ok<R>(kind: string, data: R): ResponseEnvelope<R> {
    return this.okWithStatus<R>(200, kind, data);
  }

  private okWithStatus<R>(status: number, kind: string, data: R): ResponseEnvelope<R> {
    return {
      kind,
      head: { corrId: newCorrId(), status, version: VERSION },
      data,
    };
  }

  private statusError(status: number, message: string): Error {
    const err = new Error(`local backend error: status ${status}: ${message}`);
    // eslint-disable-next-line @typescript-eslint/no-explicit-any -- attach status for callers
    (err as any)["status"] = status;
    return err;
  }
}
