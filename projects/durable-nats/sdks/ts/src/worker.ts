/**
 * Worker: subscribes to execute messages and runs registered functions.
 *
 * Flow:
 *  1. Subscribe to `workers.<group>` NATS subject.
 *  2. On ExecuteMsg: deserialize task ref (id + version).
 *  3. Send task.acquire to claim the task.
 *  4. Start heartbeat loop (setInterval ttl/2).
 *  5. Run the function via the coroutine engine (generator or plain async).
 *  6. On CoroutineResult:
 *     - done     -> task.fulfill (resolved)
 *     - error    -> task.fulfill (rejected) if retries exhausted; task.release otherwise
 *     - suspended-> task.suspend with awaiting IDs
 *  7. Clear heartbeat in finally.
 */

import { AsyncLocalStorage } from "node:async_hooks";
import { performance } from "node:perf_hooks";
import type { Network, NetworkStatus } from "./network.js";
import {
  LocalNetwork,
  NatsNetwork,
  forOrigin,
  workflowGroup,
  workflowOrigin,
  versionedQueueGroup,
  versionedWorkerSubject,
  workerSubject,
  type LocalNetworkResourceCounts,
  type NatsNetworkResourceCounts,
} from "./network.js";
import {
  ProtectedCodec,
  defaultCodec,
  encodeFailureWithCodec,
  encodeWithCodec,
  type Codec,
} from "./codec.js";
import { Context } from "./context.js";
import { FunctionRegistry, type RegisterOptions, type RegisteredFn } from "./registry.js";
import {
  EngineDiscoveryError,
  EngineIncompatibleError,
  InflightMarkerError,
  LeaseLostError,
  NetworkError,
  PayloadTooLargeError,
  ProtectedFailureError,
  isLeaseConflict,
  NondeterminismError,
  RetryPolicyMismatchError,
  TransientError,
  WorkflowInputValidationError,
  invalidInputFailureValue,
  ValueDecodeError,
  decodeStoredValueAsync,
  decodeFailureValue,
  interruptedValue,
  isInterruptedValue,
  isProtectionError,
  type ProtectionError,
  isVersionMismatch,
  isInfrastructureError,
  isRetryPolicyMismatch,
  isUnrecognizedReply,
  isNotFound,
  payloadTooLargeFailureValue,
  VersionMismatchError,
  retryPolicyMismatchIds,
  retryPolicyMismatchValue,
  statusOf,
  mapCancellationError,
  ParentCanceledError,
  CompensationOpenError,
  mapCompensationError,
} from "./errors.js";
import {
  PayloadProtection,
  ERROR_HEADER,
  isEmptyValue,
  isLifecycleSettlement,
  protocolAllowsEmptyParam,
  protocolAllowsEmptyValue,
  type PayloadProtectionOptions,
} from "./protection.js";
import {
  RunCancellation,
  parseCancellationNotice,
  sendCancellationAck,
  getCancellationForLease,
  type CancellationAckData,
  type CancelEffect,
  type CleanupHook,
  type CleanupOutcome,
} from "./cancellation.js";
import {
  assertRetryPolicyIdentity,
  classifyRetryFailure,
  defaultRetryPolicy,
  Never,
  retryAfterMs,
  retryPolicyId,
  type RetryAttemptScope,
  type RetryPolicy,
} from "./retry.js";
import {
  isWorkflowDefinition,
  validateWorkflowInput,
  type WorkflowDefinition,
  type WorkflowHandler,
} from "./definition.js";
import {
  discoverEngine,
  type EngineDiscoveryOptions,
} from "./engineDiscovery.js";
import {
  runCoroutine,
  sendTaskSuspendObserved,
  SETTLEMENT_SEQUENCE_CAPABILITY,
  type CoroutineOptions,
  type CoroutineResult,
  type Effect,
  type ReplayObservation,
} from "./coroutine.js";
import {
  WorkerOperationalEventDispatcher,
  type WorkerHandlerOutcome,
  type WorkerOperationalEvent,
  type WorkerOperationalEventStats,
  type WorkerOperationalEventsOption,
} from "./operationalEvents.js";
import type {
  ExecuteMsg,
  RequestEnvelope,
  ResponseEnvelope,
  TaskAcquireData,
  TaskFulfillData,
  TaskHeartbeatData,
  TaskReleaseData,
  TaskRetryDecision,
  TaskCreateResponse,
  DurablePromise,
  EngineInfo,
  PromiseCreateData,
  PromiseSettleData,
  Value,
  WorkerFunction,
} from "./wire.js";
import {
  RETRY_ACCOUNTING_CAPABILITY,
  validateWorkerDeclaration,
  VERSION,
} from "./wire.js";

const td = new TextDecoder();
const te = new TextEncoder();

export type WorkerFn = (ctx: Context, ...args: unknown[]) => unknown;

export interface WorkerStopOptions {
  /** Maximum time to wait for active handlers, in milliseconds. */
  timeoutMs?: number;
}

export type WorkerStopResult =
  | { outcome: "drained" }
  | { outcome: "deadline"; unknownOutcome: true; activeDeliveries: number };

export type WorkerReadinessState = "startup" | "healthy" | "degraded" | "draining" | "closed";

export type WorkerTransport = "delivery" | "request";

export type WorkerClosedReason =
  | "stopped"
  | "start_failed"
  | "engine_incompatible"
  | "connection_closed";

/** Test-only snapshot of worker process-side resources. */
export interface WorkerResourceCounts {
  readonly started: boolean;
  readonly acceptingDeliveries: boolean;
  readonly deliverySubscriptions: number;
  readonly statusSubscriptions: number;
  readonly probeTimers: number;
  readonly reconnectTimers: number;
  readonly probeInFlight: number;
  readonly heartbeatLoops: number;
  readonly pendingHeartbeats: number;
  readonly inFlight: number;
  readonly heldDeliveries: number;
  readonly activeDeliveries: number;
  readonly admissionWaiters: number;
  readonly blockedDeliveries: number;
  readonly attemptCounts: number;
  readonly suspendedWaits: number;
  readonly requestOutageFailures: number;
  readonly deliveryOutageFailures: number;
  readonly runningHandlers: number;
  readonly network: LocalNetworkResourceCounts | NatsNetworkResourceCounts | undefined;
}

export type WorkerReadiness =
  | { readonly state: "startup" }
  | { readonly state: "healthy" }
  | { readonly state: "degraded"; readonly transport: WorkerTransport }
  | { readonly state: "draining"; readonly active: number }
  | { readonly state: "closed"; readonly reason: WorkerClosedReason };

/** Default TTL for task lease in milliseconds. */
const DEFAULT_TASK_TTL_MS = 30_000;
const DEFAULT_MAX_CONCURRENCY = Number.POSITIVE_INFINITY;
const DEFAULT_CLEANUP_TIMEOUT_MS = 10_000;
const READINESS_PROBE_TIMEOUT_MS = 5_000;
const READINESS_PROBE_ID = "__durable_worker_readiness_probe__";
const OWNED_RECONNECT_BASE_MS = 250;
const OWNED_RECONNECT_MAX_MS = 5_000;
const MAX_SUSPENSION_TRACKERS = 1024;
const MAX_VERSION_MISMATCH_LOGS = 1024;
const MAX_PARKED_TASKS = 1024;
const MAX_PARKED_DELIVERIES = 1024;

const REQUEST_FAILURE_OPERATIONS = [
  "engine.info",
  "promise.create",
  "promise.get",
  "promise.register_callback",
  "promise.settle",
  "task.acquire",
  "task.create",
  "task.fulfill",
  "task.heartbeat",
  "task.release",
  "task.suspend",
] as const;

const DELIVERY_FAILURE_OPERATIONS = ["connect", "subscribe"] as const;

type RequestFailureOperation = typeof REQUEST_FAILURE_OPERATIONS[number] | "other";
type DeliveryFailureOperation = typeof DELIVERY_FAILURE_OPERATIONS[number];

type TransportFailureReason =
  | "timeout"
  | "connection_refused"
  | "connection_error"
  | "disconnected"
  | "status_503"
  | "status_5xx"
  | "other";

const REQUEST_FAILURE_OPERATION_SET: ReadonlySet<string> = new Set(
  REQUEST_FAILURE_OPERATIONS,
);

export interface WorkerOptions {
  /** NATS server URL. */
  url: string;
  /** Worker group name: subscribes to `workers.<group>`. */
  group: string;
  /** Process ID used when acquiring tasks. */
  pid: string;
  /** Task lease TTL in milliseconds. Defaults to 30_000. */
  ttl?: number;
  /** Codec for decoding promise params. */
  codec?: Codec;
  /** Protected-origin configuration. Overrides a custom clear codec. */
  payloadProtection?: PayloadProtection | PayloadProtectionOptions;
  /** Origin forwarded in requests. Defaults to group. */
  origin?: string;
  /** Route each root and its dot-delimited descendants like Client.forWorkflow. */
  workflowOrigins?: boolean;
  /** Share unversioned deliveries across replicas serving the same functions. */
  unversionedQueue?: boolean;
  /** Maximum number of handlers running at once. Defaults to unlimited. */
  maxConcurrency?: number;
  /** Capabilities that must be reported by the responding engine. */
  requiredCapabilities?: Iterable<string>;
  /** Capabilities that are useful but do not block admission. */
  optionalCapabilities?: Iterable<string>;
  /** Total engine discovery budget for each start attempt. */
  discoveryTimeoutMs?: number;
  /**
   * Maximum time a cancellation cleanup hook may run before the worker
   * records `timed_out` and acknowledges. Defaults to 10 seconds.
   */
  cleanupTimeoutMs?: number;
  /** Transient discovery retry policy. Defaults to three bounded attempts. */
  discoveryRetry?: RetryPolicy | false;
  /**
   * Receives bounded worker operational events. Delivery is best effort and
   * isolated behind a bounded queue. Defaults to no observer.
   */
  operationalEvents?: WorkerOperationalEventsOption;
}

export interface WorkerStartOptions {
  /** Total engine discovery budget, including retries, for this start. */
  timeoutMs?: number;
  /** Cancels admission before the worker subscribes. */
  signal?: AbortSignal;
}

export type LocalWorkerOptions = Pick<
  WorkerOptions,
  | "unversionedQueue"
  | "ttl"
  | "codec"
  | "payloadProtection"
  | "maxConcurrency"
  | "requiredCapabilities"
  | "optionalCapabilities"
  | "discoveryTimeoutMs"
  | "discoveryRetry"
  | "operationalEvents"
  | "cleanupTimeoutMs"
>;

function protectionFor(
  value: PayloadProtection | PayloadProtectionOptions | undefined,
): PayloadProtection | undefined {
  if (value === undefined) return undefined;
  return value instanceof PayloadProtection ? value : new PayloadProtection(value);
}

function codecFor(
  origin: string,
  fallback: Codec,
  protection: PayloadProtection | undefined,
): Codec {
  return protection === undefined ? fallback : new ProtectedCodec(origin, protection);
}

function exposedOrigin(network: Network | undefined): string | undefined {
  let current: unknown = network;
  for (let depth = 0; depth < 4 && typeof current === "object" && current !== null; depth++) {
    const record = current as Record<string, unknown>;
    if (typeof record["origin"] === "string") return record["origin"];
    if (typeof record["_origin"] === "string") return record["_origin"];
    current = record["_inner"] ?? record["inner"];
  }
  return undefined;
}

interface ResolvedWorkerOptions {
  url: string;
  group: string;
  pid: string;
  ttl: number;
  codec: Codec;
  origin: string;
  workflowOrigins?: boolean;
  unversionedQueue: boolean;
  maxConcurrency: number;
  requiredCapabilities: ReadonlySet<string>;
  optionalCapabilities: ReadonlySet<string>;
  discoveryTimeoutMs: number | undefined;
  discoveryRetry: RetryPolicy | false | undefined;
  operationalEvents: WorkerOperationalEventsOption | undefined;
  cleanupTimeoutMs: number;
}

interface InFlightEntry {
  taskId: string;
  version: number;
  ttl: number;
  intervalHandle: ReturnType<typeof setInterval>;
}

interface AdmissionWaiter {
  generation: number;
  resolve: (admitted: boolean) => void;
}

/** Local identity across re-deliveries. Wire requests always use the original ID. */
type TaskKey = string & { readonly __brand: "TaskKey" };

/**
 * Identity of one delivered execute message: the task and the version the
 * server published it at. A redelivery of the same attempt shares the key; a
 * later attempt carries a higher version.
 */
type DeliveryKey = string & { readonly __brand: "DeliveryKey" };

/**
 * Decodes the retained payloads the worker must read before user code starts
 * and returns the settled values by promise id, so the handler does not decode
 * them again. Mirrors the in-handler decode rule: a settled value is read
 * unless a non-resolved child carries the interrupted marker.
 */
async function decodePreloadedChildren(
  codec: Codec,
  preload: readonly DurablePromise[],
): Promise<Map<string, unknown>> {
  const values = new Map<string, unknown>();
  for (const child of preload) {
    codec.validateTags?.(child.tags);
    const protocolEmptyParam = isEmptyValue(child.param) &&
      protocolAllowsEmptyParam(child.state, child.tags);
    const mustDecodeParam = codec.protected === true
      ? !protocolEmptyParam
      : !isEmptyValue(child.param);
    if (mustDecodeParam) {
      await decodeStoredValueAsync(codec, child.param, child.id, "param");
    }
    const mustDecodeValue = codec.protected === true
      ? child.state !== "pending" &&
        !isLifecycleSettlement(child.state, child.value) &&
        !(
          isEmptyValue(child.value) &&
          protocolAllowsEmptyValue(child.state, child.tags)
        )
      : child.state === "resolved" ||
        (child.state !== "pending" && !isInterruptedValue(child.value));
    if (mustDecodeValue) {
      values.set(child.id, await decodeStoredValueAsync(
        codec,
        child.value,
        child.id,
        "value",
        { outcome: child.state === "resolved" ? "resolved" : "rejected" },
      ));
    }
  }
  return values;
}

export class Worker {
  private network: Network | undefined;
  private readonly providedNetwork: Network | undefined;
  private readonly natsUrl: string;
  private readonly origin: string;
  private readonly deliveryGroup: string;
  private readonly deliveryNetwork?: AsyncLocalStorage<string>;
  private readonly unversionedQueue: boolean;
  private readonly group: string;
  private readonly pid: string;
  private readonly ttl: number;
  private readonly maxConcurrency: number;
  private readonly codec: Codec;
  private readonly requiredCapabilities: ReadonlySet<string>;
  private readonly optionalCapabilities: ReadonlySet<string>;
  private readonly discoveryTimeoutMs: number | undefined;
  private readonly discoveryRetry: RetryPolicy | false | undefined;
  private readonly cleanupTimeoutMs: number;
  private readonly registry: FunctionRegistry;
  private readonly operationalEventsOption: WorkerOperationalEventsOption | undefined;
  private operationalEvents: WorkerOperationalEventDispatcher | undefined;
  private readonly suspendedWaits: Map<DeliveryKey, number> = new Map();
  private deliveryUnsubscribes: Array<() => void> = [];
  private deliverySubscriptionList: Array<{
    readonly subject: string;
    readonly queueGroup?: string;
  }> = [];
  /** Declaration sent on acquire and announce; empty for legacy-only workers. */
  private declaration: WorkerFunction[] = [];
  private readonly inFlight: Map<TaskKey, InFlightEntry> = new Map();
  private readonly pendingHeartbeats: Set<Promise<void>> = new Set();
  /** Deliveries whose heartbeat or reply lost the right to settle. */
  private readonly blockedDeliveries: Map<DeliveryKey, Error> = new Map();
  private generation = 0;
  private acceptingDeliveries = false;
  private stopRequested = false;
  private networkClosed = false;
  /**
   * Deliveries currently being handled. The server publishes execute messages
   * on core NATS, so one delivery can arrive twice; the duplicate is dropped.
   */
  private readonly heldDeliveries: Set<DeliveryKey> = new Set();
  /** Deliveries being handled, including those waiting for an admission slot. */
  private readonly activeDeliveries: Set<Promise<void>> = new Set();
  private runningHandlers = 0;
  private readonly admissionWaiters: AdmissionWaiter[] = [];
  private engineInfoValue: EngineInfo | undefined;
  /**
   * Whether the engine retained retry accounting is available. Undefined
   * until the first task or retry decision resolves the capability.
   */
  private retryAccountingAvailable: boolean | undefined;
  private retryAccountingDiscovery: Promise<boolean> | undefined;
  /**
   * Tracks per-task application failure counts across server re-deliveries.
   * task.version identifies the delivery and lease fence, but is not an
   * application retry counter. Cleared on success or final rejection.
   */
  private readonly attemptCounts: Map<TaskKey, number> = new Map();
  /** Tasks stopped by a protection failure. */
  private readonly parkedTasks = new Map<TaskKey, ProtectionError>();
  private readonly parkedDeliveries = new Set<DeliveryKey>();
  private requestNetwork: Network | undefined;
  private observedNetworkSource: Network | undefined;
  private statusUnsubscribe: (() => void) | undefined;
  private started = false;
  private hasSubscribedOnce = false;
  private subscriptionActive = false;
  private deliveryConnected = true;
  private closedReason: WorkerClosedReason | undefined;
  private hasRequestResult = false;
  private requestAvailable = false;
  private lastRequestResultAt = 0;
  private probeTimer: ReturnType<typeof setTimeout> | undefined;
  private probeScheduled = false;
  private probeInFlight = false;
  private probeToken = 0;
  private probeAbort: AbortController | undefined;
  private reconnectTimer: ReturnType<typeof setTimeout> | undefined;
  private reconnectAttempt = 0;
  private requestOutageActive = false;
  private requestOutageStartedAt = 0;
  private readonly requestOutageFailures = new Map<string, number>();
  private deliveryOutageActive = false;
  private deliveryOutageStartedAt = 0;
  private readonly deliveryOutageFailures = new Map<string, number>();
  /** Bounded suppression for the one debug log per refused task version. */
  private readonly versionMismatchLogs = new Set<DeliveryKey>();
  /**
   * Cancellation state for deliveries currently held by this worker. Entries
   * are removed when the delivery ends, so the map is bounded by the
   * worker's active deliveries.
   */
  private readonly cancellationRuns = new Map<DeliveryKey, RunCancellation>();
  /**
   * Cleanup and acknowledgement work still in flight after a delivery ends.
   * Each active delivery contributes at most one entry.
   */
  private readonly pendingCancellationCleanups = new Set<Promise<void>>();

  private constructor(
    natsUrl: string,
    origin: string,
    opts: ResolvedWorkerOptions,
    registry: FunctionRegistry,
    network?: Network,
  ) {
    this.natsUrl = natsUrl;
    this.origin = origin;
    this.unversionedQueue = opts.unversionedQueue;
    this.deliveryGroup = opts.workflowOrigins ? workflowGroup(origin, opts.group) : opts.group;
    if (opts.workflowOrigins) {
      if (opts.codec.protected) throw new TypeError("Workflow origins do not support protected codecs");
      this.deliveryNetwork = new AsyncLocalStorage<string>();
    }
    if (opts.codec.protected === true && network !== undefined) {
      const exposed = exposedOrigin(network);
      if (exposed !== undefined && exposed !== origin) {
        throw new TypeError("transport origin does not match the configured protection origin");
      }
    }
    if (opts.discoveryRetry !== undefined && opts.discoveryRetry !== false) {
      assertRetryPolicyIdentity(opts.discoveryRetry);
    }
    this.network = network;
    this.providedNetwork = network;
    this.group = opts.group;
    this.pid = opts.pid;
    this.ttl = opts.ttl;
    this.maxConcurrency = opts.maxConcurrency;
    this.codec = opts.codec;
    this.requiredCapabilities = opts.requiredCapabilities;
    this.optionalCapabilities = opts.optionalCapabilities;
    this.discoveryTimeoutMs = opts.discoveryTimeoutMs;
    this.discoveryRetry = opts.discoveryRetry;
    this.cleanupTimeoutMs = opts.cleanupTimeoutMs;
    this.registry = registry;
    this.operationalEventsOption = opts.operationalEvents;
    this.operationalEvents = opts.operationalEvents === undefined
      ? undefined
      : new WorkerOperationalEventDispatcher(opts.operationalEvents);
  }

  /** NATS subject for workers using workflowOrigins in the given namespace. */
  static workflowSubject(namespace: string, group: string): string {
    return workerSubject(workflowGroup(namespace, group));
  }

  static async connect(opts: WorkerOptions): Promise<Worker> {
    const origin = opts.origin ?? opts.group;
    const protection = protectionFor(opts.payloadProtection);
    const full: ResolvedWorkerOptions = {
      url: opts.url,
      group: opts.group,
      pid: opts.pid,
      ttl: opts.ttl ?? DEFAULT_TASK_TTL_MS,
      codec: codecFor(origin, opts.codec ?? defaultCodec, protection),
      origin,
      workflowOrigins: opts.workflowOrigins ?? false,
      unversionedQueue: opts.unversionedQueue ?? false,
      maxConcurrency: normalizeMaxConcurrency(opts.maxConcurrency),
      requiredCapabilities: normalizeCapabilities(opts.requiredCapabilities, "requiredCapabilities"),
      optionalCapabilities: normalizeCapabilities(opts.optionalCapabilities, "optionalCapabilities"),
      discoveryTimeoutMs: normalizeDiscoveryTimeout(opts.discoveryTimeoutMs),
      discoveryRetry: opts.discoveryRetry,
      operationalEvents: opts.operationalEvents,
      cleanupTimeoutMs: normalizeCleanupTimeout(opts.cleanupTimeoutMs),
    };
    return new Worker(opts.url, origin, full, new FunctionRegistry());
  }

  /**
   * Create a Worker backed by a LocalNetwork for testing.
   * The provided network is used for all server interactions.
   */
  static createLocal(
    network: Network,
    group: string,
    pid: string,
    opts: LocalWorkerOptions = {},
  ): Worker {
    const protection = protectionFor(opts.payloadProtection);
    const full: ResolvedWorkerOptions = {
      url: "",
      group,
      pid,
      ttl: opts.ttl ?? DEFAULT_TASK_TTL_MS,
      codec: codecFor(group, opts.codec ?? defaultCodec, protection),
      origin: group,
      unversionedQueue: opts.unversionedQueue ?? false,
      maxConcurrency: normalizeMaxConcurrency(opts.maxConcurrency),
      requiredCapabilities: normalizeCapabilities(opts.requiredCapabilities, "requiredCapabilities"),
      optionalCapabilities: normalizeCapabilities(opts.optionalCapabilities, "optionalCapabilities"),
      discoveryTimeoutMs: normalizeDiscoveryTimeout(opts.discoveryTimeoutMs),
      discoveryRetry: opts.discoveryRetry,
      operationalEvents: opts.operationalEvents,
      cleanupTimeoutMs: normalizeCleanupTimeout(opts.cleanupTimeoutMs),
    };
    return new Worker("", group, full, new FunctionRegistry(), network);
  }

  /** Discovery metadata observed during admission, when a check ran. */
  get engineInfo(): EngineInfo | undefined {
    return this.engineInfoValue;
  }

  /**
   * Point-in-time counters for operational event delivery. The counters are
   * process-local and reset when the worker starts again.
   */
  operationalEventStats(): WorkerOperationalEventStats {
    return this.operationalEvents?.stats() ?? { dropped: 0, failed: 0 };
  }

  /**
   * Point-in-time readiness of this worker. Synchronous, read-only, and never
   * starts a request.
   */
  readiness(): WorkerReadiness {
    if (this.closedReason !== undefined) {
      return { state: "closed", reason: this.closedReason };
    }
    if (this.stopRequested) {
      return { state: "draining", active: this.runningHandlers };
    }
    if (!this.started || !this.hasSubscribedOnce) {
      return { state: "startup" };
    }
    if (!this.subscriptionActive || !this.deliveryConnected) {
      return { state: "degraded", transport: "delivery" };
    }
    if (!this.hasRequestResult) {
      return { state: "startup" };
    }
    if (!this.requestAvailable) {
      return { state: "degraded", transport: "request" };
    }
    return { state: "healthy" };
  }

  /**
   * Application failures charged to `taskId` in this worker process.
   *
   * This is the worker-local counter used by the application retry policy.
   * Transport recovery, lease loss, suspension and replay divergence do not
   * increment it. A replacement worker starts at 0. Outside a handler, pass
   * the scoped client origin for scheduled IDs that do not encode their root.
   */
  retryAttempt(taskId: string, origin?: string): number {
    return this.attemptCounts.get(this.taskKey(taskId, origin)) ?? 0;
  }

  /** Redacted reason for a run parked by payload protection. */
  parkedTaskReason(taskId: string): string | undefined {
    return this.parkedTasks.get(this.taskKey(taskId))?.reason;
  }

  /**
   * Where the application retry budget is accounted after capability
   * resolution. Before the first task or retry decision this reports
   * `"worker-local"` rather than claiming durability.
   */
  retryAccountingMode(): RetryAttemptScope {
    return this.retryAccountingAvailable === true ? "run-wide" : "worker-local";
  }

  /** @internal Counts for resource-bound tests; not part of the supported API. */
  resourceCountsForTest(): WorkerResourceCounts {
    const network =
      this.network instanceof LocalNetwork || this.network instanceof NatsNetwork
        ? this.network.resourceCountsForTest()
        : undefined;
    return {
      started: this.started,
      acceptingDeliveries: this.acceptingDeliveries,
      deliverySubscriptions: this.deliveryUnsubscribes.length,
      statusSubscriptions: this.statusUnsubscribe === undefined ? 0 : 1,
      probeTimers: this.probeTimer === undefined ? 0 : 1,
      reconnectTimers: this.reconnectTimer === undefined ? 0 : 1,
      probeInFlight: this.probeInFlight ? 1 : 0,
      heartbeatLoops: this.inFlight.size,
      pendingHeartbeats: this.pendingHeartbeats.size,
      inFlight: this.inFlight.size,
      heldDeliveries: this.heldDeliveries.size,
      activeDeliveries: this.activeDeliveries.size,
      admissionWaiters: this.admissionWaiters.length,
      blockedDeliveries: this.blockedDeliveries.size,
      attemptCounts: this.attemptCounts.size,
      suspendedWaits: this.suspendedWaits.size,
      requestOutageFailures: this.requestOutageFailures.size,
      deliveryOutageFailures: this.deliveryOutageFailures.size,
      runningHandlers: this.runningHandlers,
      network,
    };
  }

  /** @internal Delivery subscriptions, for routing tests. */
  subscriptionSubjectsForTest(): ReadonlyArray<{
    readonly subject: string;
    readonly queueGroup?: string;
  }> {
    return this.deliverySubscriptionList.map((entry) => ({ ...entry }));
  }

  /**
   * Register a named function handler.
   * Can be a plain async function OR a generator function.
   */
  register<Input, Output>(
    definition: WorkflowDefinition<Input, Output>,
    handler: WorkflowHandler<Input, Output>,
    opts?: RegisterOptions,
  ): void;
  register<Input, Output>(
    definition: WorkflowDefinition<Input, Output> & {
      readonly handler: (ctx: Context, input: Input) => unknown;
    },
    opts?: RegisterOptions,
  ): void;
  register(name: string, fn: WorkerFn, opts?: RegisterOptions): void;
  register(
    nameOrDefinition: unknown,
    handlerOrOpts?: unknown,
    maybeOpts: RegisterOptions = {},
  ): void {
    if (this.started) {
      throw new Error("cannot register a function after the worker has started");
    }
    if (typeof nameOrDefinition === "string") {
      if (typeof handlerOrOpts !== "function") {
        throw new TypeError(`register("${nameOrDefinition}") requires a handler function`);
      }
      this.registry.register(
        nameOrDefinition,
        handlerOrOpts as (...args: unknown[]) => unknown,
        maybeOpts,
      );
      return;
    }

    if (!isWorkflowDefinition(nameOrDefinition)) {
      throw new TypeError("worker.register() requires a function name or workflow definition");
    }
    const handler = typeof handlerOrOpts === "function"
      ? handlerOrOpts
      : nameOrDefinition.handler;
    if (typeof handler !== "function") {
      throw new TypeError(`register("${nameOrDefinition.name}") requires a handler function`);
    }
    const opts = typeof handlerOrOpts === "function" || handlerOrOpts === undefined
      ? maybeOpts
      : handlerOrOpts as RegisterOptions;
    this.registry.registerDefinition(
      nameOrDefinition,
      handler as (...args: unknown[]) => unknown,
      opts,
    );
  }

  /**
   * Start listening for execute messages on `workers.<group>`.
   * Connects to NATS on first call; errors propagate here so unreachable NATS
   * surfaces immediately rather than at construction time.
   */
  async start(options: WorkerStartOptions = {}): Promise<void> {
    const generation = ++this.generation;
    this.started = true;
    if (this.operationalEventsOption !== undefined) {
      this.operationalEvents?.shutdown();
      this.operationalEvents = new WorkerOperationalEventDispatcher(
        this.operationalEventsOption,
      );
    }
    this.suspendedWaits.clear();
    this.stopRequested = false;
    this.closedReason = undefined;
    this.acceptingDeliveries = false;
    this.hasSubscribedOnce = false;
    this.subscriptionActive = false;
    this.deliveryConnected = true;
    this.hasRequestResult = false;
    this.requestAvailable = false;
    this.lastRequestResultAt = 0;
    this.reconnectAttempt = 0;
    this.clearReconnectTimer();
    this.stopProbe();
    this.resetOutageTracking();
    this.versionMismatchLogs.clear();
    this.statusUnsubscribe?.();
    this.statusUnsubscribe = undefined;
    this.clearDeliverySubscriptions();
    this.engineInfoValue = undefined;
    this.retryAccountingAvailable = undefined;
    this.retryAccountingDiscovery = undefined;
    this.declaration = [];
    const discoveryTimeoutMs = options.timeoutMs === undefined
      ? this.discoveryTimeoutMs
      : normalizeDiscoveryTimeout(options.timeoutMs);
    if (options.signal?.aborted) throw startAbortReason(options.signal);

    try {
      this.declaration = this.buildDeclaration();
      if (this.requiredCapabilities.size > 0 || this.optionalCapabilities.size > 0) {
        await this.admitEngine(options.signal, discoveryTimeoutMs);
      }
      if (options.signal?.aborted) throw startAbortReason(options.signal);
      if (!this.isCurrentStart(generation)) return;

      const network = await this.ensureNetwork();
      if (!this.isCurrentStart(generation)) {
        if (this.stopRequested && generation === this.generation) {
          await this.closeAbandonedNetwork(network);
        }
        return;
      }
      await this.subscribeDeliveries(network, generation);
    } catch (error) {
      if (generation === this.generation && !options.signal?.aborted && !isAbortError(error)) {
        this.closedReason = error instanceof EngineIncompatibleError
          ? "engine_incompatible"
          : "start_failed";
      }
      throw error;
    }
  }

  private async subscribeDeliveries(network: Network, generation: number): Promise<void> {
    const registrations = [...this.registry.registrations()];
    const hasLegacy = registrations.some((registered) => registered.version === undefined);
    const versioned = registrations.filter(
      (registered): registered is RegisteredFn & { version: string } =>
        registered.version !== undefined,
    );
    const subscriptions: Array<{
      subject: string;
      queueGroup?: string;
    }> = [];
    if (hasLegacy) {
      const subject = workerSubject(this.deliveryGroup);
      subscriptions.push(this.unversionedQueue ? { subject, queueGroup: subject } : { subject });
    }
    for (const registered of versioned) {
      subscriptions.push({
        subject: versionedWorkerSubject(this.deliveryGroup, registered.version),
        queueGroup: versionedQueueGroup(registered.name, registered.version),
      });
    }

    this.acceptingDeliveries = true;
    const unsubscribes: Array<() => void> = [];
    try {
      for (const subscription of subscriptions) {
        const unsubscribe = await network.subscribe(
          subscription.subject,
          (raw) => {
            if (!this.isAccepting(generation)) return;
            const handling = this.handleExecuteMsg(raw, generation);
            this.activeDeliveries.add(handling);
            void handling.then(
              () => this.activeDeliveries.delete(handling),
              () => this.activeDeliveries.delete(handling),
            );
          },
          subscription.queueGroup === undefined
            ? undefined
            : { queueGroup: subscription.queueGroup },
        );
        unsubscribes.push(unsubscribe);
      }
    } catch (error) {
      if (generation === this.generation) this.acceptingDeliveries = false;
      for (const unsubscribe of unsubscribes) unsubscribe();
      throw error;
    }
    if (!this.isCurrentStart(generation)) {
      for (const unsubscribe of unsubscribes) unsubscribe();
      if (this.stopRequested && generation === this.generation) {
        await this.closeAbandonedNetwork(network);
      }
      return;
    }
    this.clearDeliverySubscriptions();
    this.deliveryUnsubscribes = unsubscribes;
    this.deliverySubscriptionList = subscriptions;
    this.subscriptionActive = true;
    this.hasSubscribedOnce = true;
    this.deliveryConnected = true;
    this.attachStatus(network);
    this.endDeliveryOutage();
    if (this.declaration.length > 0) this.announce(network);
  }

  private clearDeliverySubscriptions(): void {
    const unsubscribes = this.deliveryUnsubscribes;
    this.deliveryUnsubscribes = [];
    this.deliverySubscriptionList = [];
    for (const unsubscribe of unsubscribes) {
      try {
        unsubscribe();
      } catch {
        // The transport may already have dropped the subscription.
      }
    }
  }

  private buildDeclaration(): WorkerFunction[] {
    const registrations = [...this.registry.registrations()];
    const hasVersioned = registrations.some((registered) => registered.version !== undefined);
    // A legacy-only worker keeps its historical acquire request byte for
    // byte. A versioned worker declares every registration, legacy included,
    // so a mixed worker can serve both subject families.
    if (!hasVersioned) return [];
    const declaration = registrations.map((registered) => ({
      function: registered.name,
      ...(registered.version !== undefined ? { version: registered.version } : {}),
    }));
    validateWorkerDeclaration(declaration);
    return declaration;
  }

  private announce(network: Network): void {
    const data = {
      group: this.deliveryGroup,
      ...(this.declaration.length > 0 ? { declaration: this.declaration } : {}),
    };
    void network.send({
      kind: "worker.announce",
      head: { corrId: "", version: "" },
      data,
    }).catch((error: unknown) => {
      const cause = error instanceof Error ? error.message : String(error);
      console.warn(`[worker] worker.announce failed: ${cause}`);
    });
  }

  private isCurrentStart(generation: number): boolean {
    return generation === this.generation && !this.stopRequested;
  }

  private isAccepting(generation: number): boolean {
    return this.acceptingDeliveries && this.isCurrentStart(generation);
  }

  private async closeAbandonedNetwork(network: Network): Promise<void> {
    if (network === this.providedNetwork || this.network !== network || this.networkClosed) return;
    await network.close();
    this.networkClosed = true;
  }

  private async ensureNetwork(): Promise<Network> {
    if (this.network && !this.networkClosed) return this.network;
    try {
      this.network = await NatsNetwork.connect({ url: this.natsUrl }, this.origin);
      this.networkClosed = false;
      this.requestNetwork = undefined;
      this.observedNetworkSource = undefined;
      return this.network;
    } catch (err) {
      const cause = err instanceof Error ? err.message : String(err);
      throw new NetworkError(`NATS connect to ${this.natsUrl} failed: ${cause}`, err);
    }
  }

  private requestNetworkFor(network: Network): Network {
    if (this.requestNetwork && this.observedNetworkSource === network) {
      return this.requestNetwork;
    }
    this.observedNetworkSource = network;
    this.requestNetwork = observeNetwork(network, (reached, countsAsFirst, operation, error) => {
      this.recordRequestResult(reached, countsAsFirst, operation, error);
    });
    return this.requestNetwork;
  }

  private async admitEngine(
    signal: AbortSignal | undefined,
    timeoutMs: number | undefined,
  ): Promise<void> {
    const admissionNetwork: Network = {
      send: async (env, options) => {
        const network = await this.ensureNetwork();
        return this.requestNetworkFor(network).send(env, options);
      },
      subscribe: async (subject, cb) => (await this.ensureNetwork()).subscribe(subject, cb),
      publish: async (subject, data) => (await this.ensureNetwork()).publish(subject, data),
      close: async () => {
        await this.network?.close();
      },
    };
    const discoveryOptions: EngineDiscoveryOptions = {
      transport: "nats",
      signal,
      timeoutMs,
      retry: this.discoveryRetry,
    };

    let info: EngineInfo;
    try {
      info = await discoverEngine(admissionNetwork, discoveryOptions);
    } catch (error) {
      if (signal?.aborted) throw startAbortReason(signal);
      if (this.requiredCapabilities.size === 0 && error instanceof EngineDiscoveryError) {
        console.warn(`[worker] optional engine discovery unavailable: ${error.message}`);
        return;
      }
      if (error instanceof EngineIncompatibleError && this.requiredCapabilities.size > 0) {
        const missing = [...this.requiredCapabilities].sort();
        throw new EngineIncompatibleError(
          `${error.message}; missing required capabilities: ${missing.join(", ")}`,
          {
            missingCapabilities: missing,
            engineInfo: error.engineInfo,
            status: error.status,
            cause: error,
          },
        );
      }
      throw error;
    }

    this.engineInfoValue = info;
    const available = new Set(info.capabilities);
    const missingRequired = [...this.requiredCapabilities]
      .filter((capability) => !available.has(capability))
      .sort();
    if (missingRequired.length > 0) {
      throw new EngineIncompatibleError(
        `engine is missing required capabilities: ${missingRequired.join(", ")}`,
        { missingCapabilities: missingRequired, engineInfo: info },
      );
    }

    const missingOptional = [...this.optionalCapabilities]
      .filter((capability) => !available.has(capability))
      .sort();
    if (missingOptional.length > 0) {
      console.warn(
        `[worker] optional engine capabilities unavailable: ${missingOptional.join(", ")}`,
      );
    }
  }

  /** Stop intake, join active deliveries, and close an SDK-owned connection. */
  async stop(): Promise<void>;
  async stop(options: WorkerStopOptions): Promise<WorkerStopResult>;
  async stop(options?: WorkerStopOptions): Promise<void | WorkerStopResult> {
    const timeoutMs = options?.timeoutMs;
    if (timeoutMs !== undefined && (!Number.isFinite(timeoutMs) || timeoutMs < 0)) {
      throw new RangeError("stop timeoutMs must be a finite non-negative number");
    }
    this.acceptingDeliveries = false;
    this.stopRequested = true;
    this.subscriptionActive = false;
    this.stopProbe();
    this.clearReconnectTimer();
    this.clearDeliverySubscriptions();
    this.cancelAdmissionWaiters();

    const drain = this.joinActiveDeliveries()
      .then(() => this.retireHeartbeats())
      .then(() => this.joinCancellationCleanups());
    if (timeoutMs === undefined) {
      await drain;
      await this.finishStop();
      return;
    } else {
      let deadlineHandle: ReturnType<typeof setTimeout> | undefined;
      const deadline = new Promise<"deadline">((resolve) => {
        deadlineHandle = setTimeout(() => resolve("deadline"), timeoutMs);
      });
      const winner = await Promise.race([drain.then(() => "drained" as const), deadline]);
      if (winner === "drained" && deadlineHandle !== undefined) {
        clearTimeout(deadlineHandle);
      }
      const result: WorkerStopResult = winner === "drained"
        ? { outcome: "drained" }
        : { outcome: "deadline", unknownOutcome: true, activeDeliveries: this.runningHandlers };
      await this.finishStop();
      return result;
    }
  }

  private async finishStop(): Promise<void> {
    try {
      await this.closeNetwork();
    } finally {
      this.closedReason ??= "stopped";
      this.operationalEvents?.shutdown();
      this.suspendedWaits.clear();
      this.blockedDeliveries.clear();
      this.versionMismatchLogs.clear();
      this.resetOutageTracking();
      this.statusUnsubscribe?.();
      this.statusUnsubscribe = undefined;
    }
  }

  private async closeNetwork(): Promise<void> {
    const network = this.network;
    if (!network) return;
    if (network === this.providedNetwork) return;
    this.networkClosed = true;
    await network.close();
  }

  private cancelAdmissionWaiters(): void {
    const waiters = this.admissionWaiters.splice(0);
    for (const waiter of waiters) waiter.resolve(false);
  }

  private async joinActiveDeliveries(): Promise<void> {
    while (
      this.activeDeliveries.size > 0 ||
      this.pendingCancellationCleanups.size > 0
    ) {
      await Promise.allSettled([
        ...this.activeDeliveries,
        ...this.pendingCancellationCleanups,
      ]);
    }
  }

  private async joinCancellationCleanups(): Promise<void> {
    while (this.pendingCancellationCleanups.size > 0) {
      await Promise.allSettled([...this.pendingCancellationCleanups]);
    }
  }

  private startHeartbeat(taskId: string, version: number, ttl: number): void {
    const intervalMs = Math.max(1000, Math.floor(ttl / 2));
    const key = this.taskKey(taskId);
    const existing = this.inFlight.get(key);
    if (existing) clearInterval(existing.intervalHandle);
    const handle = setInterval(() => {
      const entry = this.inFlight.get(key);
      if (!entry || entry.intervalHandle !== handle) return;
      this.beginHeartbeat(taskId, version);
    }, intervalMs);
    this.inFlight.set(key, { taskId, version, ttl, intervalHandle: handle });
  }

  private beginHeartbeat(taskId: string, version: number): void {
    const pending = this.sendHeartbeat(taskId, version);
    this.pendingHeartbeats.add(pending);
    const untrack = (): void => {
      this.pendingHeartbeats.delete(pending);
    };
    void pending.then(untrack, untrack);
  }

  private async retireHeartbeats(): Promise<void> {
    for (const entry of this.inFlight.values()) {
      clearInterval(entry.intervalHandle);
    }
    this.inFlight.clear();
    while (this.pendingHeartbeats.size > 0) {
      await Promise.allSettled([...this.pendingHeartbeats]);
    }
  }

  private attachStatus(network: Network): void {
    this.statusUnsubscribe?.();
    const applicationOwned = network === this.providedNetwork;
    this.statusUnsubscribe = network.onStatus?.((status) => {
      this.handleTransportStatus(status, applicationOwned);
    });
  }

  private handleTransportStatus(status: NetworkStatus, applicationOwned: boolean): void {
    if (status.type === "disconnect" || status.type === "reconnecting") {
      this.deliveryConnected = false;
      this.beginDeliveryOutage("subscribe", "disconnected");
      return;
    }
    if (status.type === "reconnect") {
      this.deliveryConnected = true;
      this.reconnectAttempt = 0;
      if (this.subscriptionActive) this.endDeliveryOutage();
      return;
    }
    if (status.type !== "close") return;

    this.deliveryConnected = false;
    if (this.stopRequested || this.closedReason !== undefined) return;
    if (applicationOwned) {
      this.subscriptionActive = false;
      this.closedReason = "connection_closed";
      this.stopProbe();
      return;
    }

    this.subscriptionActive = false;
    this.beginDeliveryOutage("connect", "disconnected");
    this.networkClosed = true;
    this.network = undefined;
    this.requestNetwork = undefined;
    this.observedNetworkSource = undefined;
    this.clearDeliverySubscriptions();
    this.scheduleOwnedReconnect();
  }

  private scheduleOwnedReconnect(): void {
    if (this.reconnectTimer !== undefined) return;
    if (this.stopRequested || this.closedReason !== undefined) return;
    const exponent = Math.min(this.reconnectAttempt, 5);
    const ceiling = Math.min(
      OWNED_RECONNECT_MAX_MS,
      OWNED_RECONNECT_BASE_MS * 2 ** exponent,
    );
    const delay = jitteredCeiling(ceiling);
    this.reconnectAttempt++;
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = undefined;
      void this.reconnectOwned();
    }, delay);
  }

  private async reconnectOwned(): Promise<void> {
    if (this.stopRequested || this.closedReason !== undefined) return;
    const generation = this.generation;
    let network: Network;
    try {
      network = await this.ensureNetwork();
    } catch (error) {
      if (generation !== this.generation || this.stopRequested) return;
      this.noteDeliveryFailure("connect", error);
      this.scheduleOwnedReconnect();
      return;
    }
    if (generation !== this.generation || this.stopRequested) return;
    try {
      await this.subscribeDeliveries(network, generation);
      if (!this.subscriptionActive) return;
      this.reconnectAttempt = 0;
    } catch (error) {
      if (generation !== this.generation || this.stopRequested) return;
      this.noteDeliveryFailure("subscribe", error);
      this.scheduleOwnedReconnect();
    }
  }

  private clearReconnectTimer(): void {
    if (this.reconnectTimer === undefined) return;
    clearTimeout(this.reconnectTimer);
    this.reconnectTimer = undefined;
  }

  private recordRequestResult(
    reached: boolean,
    countsAsFirst: boolean,
    operation: string = "other",
    error?: unknown,
  ): void {
    if (countsAsFirst) this.hasRequestResult = true;
    this.requestAvailable = reached;
    this.lastRequestResultAt = Date.now();
    if (reached) {
      this.endRequestOutage();
    } else if (isRequestTransportFailure(error)) {
      this.noteRequestFailure(operation, error);
    }
    if (this.hasRequestResult) this.startProbeTimer();
  }

  private livenessCadenceMs(): number {
    return Math.max(1000, Math.floor(this.ttl / 2));
  }

  private startProbeTimer(): void {
    if (this.probeScheduled) return;
    if (this.stopRequested || this.closedReason !== undefined) return;
    this.scheduleProbe(this.nextProbeDelayMs());
  }

  private scheduleProbe(delayMs: number): void {
    if (this.probeScheduled) return;
    if (this.stopRequested || this.closedReason !== undefined) return;
    this.probeScheduled = true;
    this.probeTimer = setTimeout(() => {
      this.probeTimer = undefined;
      this.probeScheduled = false;
      this.onProbeTick();
    }, delayMs);
  }

  private nextProbeDelayMs(): number {
    const cadence = this.livenessCadenceMs();
    if (this.requestAvailable) return cadence;
    return cadence + Math.floor(Math.random() * cadence);
  }

  private onProbeTick(): void {
    if (this.stopRequested || this.closedReason !== undefined) return;
    if (!this.hasRequestResult || this.probeInFlight) return;
    if (Date.now() - this.lastRequestResultAt < this.livenessCadenceMs()) {
      this.scheduleProbe(this.nextProbeDelayMs());
      return;
    }
    void this.runProbe().finally(() => this.scheduleProbe(this.nextProbeDelayMs()));
  }

  private async runProbe(): Promise<void> {
    if (this.probeInFlight) return;
    const network = this.network;
    if (!network || this.stopRequested || this.closedReason !== undefined) return;

    this.probeInFlight = true;
    const token = ++this.probeToken;
    const controller = new AbortController();
    this.probeAbort = controller;
    let timeoutHandle: ReturnType<typeof setTimeout> | undefined;
    const timeout = new Promise<"timeout">((resolve) => {
      timeoutHandle = setTimeout(() => resolve("timeout"), READINESS_PROBE_TIMEOUT_MS);
    });
    const env: RequestEnvelope<{ id: string }> = {
      kind: "promise.get",
      head: { corrId: "", version: "" },
      data: { id: READINESS_PROBE_ID },
    };

    try {
      const request = Promise.resolve().then(() =>
        network.send<{ id: string }, unknown>(env, { signal: controller.signal }),
      );
      const outcome = await Promise.race([
        request.then(
          () => ({ reached: true, timedOut: false, error: undefined as unknown }),
          (error: unknown) => ({
            reached: errorReachedEngine(error),
            timedOut: false,
            error,
          }),
        ),
        timeout.then(() => ({
          reached: false,
          timedOut: true,
          error: new NetworkError("liveness probe timed out") as unknown,
        })),
      ]);
      if (outcome.timedOut) controller.abort();
      if (this.stopRequested || this.closedReason !== undefined) return;
      if (token !== this.probeToken) return;
      this.recordRequestResult(outcome.reached, false, "promise.get", outcome.error);
    } finally {
      clearTimeout(timeoutHandle);
      if (token === this.probeToken) {
        this.probeInFlight = false;
        this.probeAbort = undefined;
      }
    }
  }

  private stopProbe(): void {
    if (this.probeTimer !== undefined) {
      clearTimeout(this.probeTimer);
      this.probeTimer = undefined;
    }
    this.probeScheduled = false;
    this.probeToken++;
    this.probeAbort?.abort();
    this.probeAbort = undefined;
    this.probeInFlight = false;
  }

  private noteRequestFailure(operation: string, error: unknown): void {
    const normalized = normalizeRequestOperation(operation);
    const reason = classifyTransportFailure(error);
    if (!this.requestOutageActive) {
      this.requestOutageActive = true;
      this.requestOutageStartedAt = Date.now();
      this.requestOutageFailures.clear();
      console.warn(
        `[worker] request transport unavailable operation=${normalized} ` +
          `reason=${reason} next=${this.requestNextAction()}`,
      );
    }
    this.requestOutageFailures.set(
      normalized,
      (this.requestOutageFailures.get(normalized) ?? 0) + 1,
    );
  }

  private endRequestOutage(): void {
    if (!this.requestOutageActive) return;
    const durationMs = Math.max(0, Date.now() - this.requestOutageStartedAt);
    const failures = formatFailureCounts(this.requestOutageFailures);
    this.requestOutageActive = false;
    this.requestOutageFailures.clear();
    console.info(
      `[worker] request transport restored duration_ms=${durationMs} failures=${failures}`,
    );
  }

  private requestNextAction(): string {
    return this.inFlight.size > 0
      ? "keep lease renewal on the TTL cadence"
      : "probe with bounded jitter";
  }

  private beginDeliveryOutage(
    operation: DeliveryFailureOperation,
    reason: TransportFailureReason,
  ): void {
    if (this.deliveryOutageActive) return;
    this.deliveryOutageActive = true;
    this.deliveryOutageStartedAt = Date.now();
    this.deliveryOutageFailures.clear();
    console.warn(
      `[worker] delivery transport unavailable operation=${operation} ` +
        `reason=${reason} next=resubscribe with bounded backoff`,
    );
  }

  private noteDeliveryFailure(
    operation: DeliveryFailureOperation,
    error: unknown,
  ): void {
    this.beginDeliveryOutage(operation, classifyTransportFailure(error));
    this.deliveryOutageFailures.set(
      operation,
      (this.deliveryOutageFailures.get(operation) ?? 0) + 1,
    );
  }

  private endDeliveryOutage(): void {
    if (!this.deliveryOutageActive) return;
    const durationMs = Math.max(0, Date.now() - this.deliveryOutageStartedAt);
    const failures = formatFailureCounts(this.deliveryOutageFailures);
    this.deliveryOutageActive = false;
    this.deliveryOutageFailures.clear();
    console.info(
      `[worker] delivery transport restored duration_ms=${durationMs} failures=${failures}`,
    );
  }

  private logRequestFailure(
    level: "warn" | "error",
    message: string,
    error: unknown,
  ): void {
    const cause = error instanceof TransientError ? error.cause : error;
    if (isRequestTransportFailure(error)) {
      console.debug(message, cause);
      return;
    }
    if (level === "warn") console.warn(message, cause);
    else console.error(message, cause);
  }

  private resetOutageTracking(): void {
    this.requestOutageActive = false;
    this.requestOutageFailures.clear();
    this.deliveryOutageActive = false;
    this.deliveryOutageFailures.clear();
  }

  private coroutineCapabilities(): Pick<
    CoroutineOptions,
    "capabilities" | "discoverCapabilities"
  > {
    if (this.engineInfoValue !== undefined) {
      return { capabilities: new Set(this.engineInfoValue.capabilities) };
    }
    return {
      discoverCapabilities: async () => {
        if (this.engineInfoValue !== undefined) {
          return new Set(this.engineInfoValue.capabilities);
        }
        const network = this.network;
        if (network instanceof LocalNetwork) {
          return new Set(
            network.capabilities.promiseSettlementSequence
              ? [SETTLEMENT_SEQUENCE_CAPABILITY]
              : [],
          );
        }
        try {
          const info = await discoverEngine(this.net, { transport: "nats", retry: false });
          this.engineInfoValue = info;
          return new Set(info.capabilities);
        } catch {
          return undefined;
        }
      },
    };
  }

  private get net(): Network {
    if (!this.network) {
      throw new Error("Worker not started");
    }
    const origin = this.deliveryNetwork?.getStore();
    const current = this.requestNetworkFor(this.network);
    return origin === undefined ? current : forOrigin(current, origin, this.origin);
  }

  private stopHeartbeat(taskId: string, version?: number): void {
    const key = this.taskKey(taskId);
    const entry = this.inFlight.get(key);
    if (!entry) return;
    if (version !== undefined && entry.version !== version) return;
    clearInterval(entry.intervalHandle);
    this.inFlight.delete(key);
  }

  private async sendHeartbeat(taskId: string, version: number): Promise<void> {
    const data: TaskHeartbeatData = {
      pid: this.pid,
      tasks: [{ id: taskId, version }],
    };
    const env: RequestEnvelope<TaskHeartbeatData> = {
      kind: "task.heartbeat",
      head: { corrId: "", version: "" },
      data,
    };
    try {
      const response = await this.net.send<
        TaskHeartbeatData,
        { status?: number; cancellations?: unknown[] }
      >(env);
      this.observeHeartbeatCancellations(
        taskId,
        version,
        response.data?.cancellations,
      );
    } catch (err) {
      if (isUnrecognizedReply(err)) {
        this.blockedDeliveries.set(this.deliveryKey(taskId, version), err);
        this.stopHeartbeat(taskId, version);
        return;
      }
      if (isLeaseConflict(err)) {
        const key = this.deliveryKey(taskId, version);
        if (!this.blockedDeliveries.has(key)) {
          console.warn(
            `[worker] heartbeat refused, ownership lost task_id=${taskId} version=${version}`,
          );
        }
        this.blockedDeliveries.set(key, new LeaseLostError(taskId, version, err));
        this.stopHeartbeat(taskId, version);
        return;
      }
      // Other heartbeat failures are non-fatal; the server reclaims the lease.
    }
  }

  private observeCancellationRun(run: RunCancellation, version: number): void {
    const pending = (async () => {
      if (run.lease === undefined) {
        try {
          const found = await getCancellationForLease(this.net, run.runId);
          if (found !== undefined) run.setRecord(found.cancellation);
        } catch {
          // A failed read leaves the lease-loss behavior unchanged.
        }
      }
      await this.startCancellationCleanup(run, version);
    })();
    this.trackCancellationCleanup(pending);
  }

  private trackCancellationCleanup(pending: Promise<void>): void {
    this.pendingCancellationCleanups.add(pending);
    void pending.finally(() => {
      this.pendingCancellationCleanups.delete(pending);
    });
  }

  private async startCancellationCleanup(
    run: RunCancellation,
    version: number,
  ): Promise<void> {
    const hook = run.cleanupHook;
    if (hook === undefined) {
      if (!run.beginNoHookCleanup()) return;
      await this.acknowledgeCancellation(run, version, "skipped", {
        certainty: "unknown",
        evidence: "worker could not determine the effect",
      });
      return;
    }
    if (!run.beginCleanup()) return;
    const { outcome, effect } = await this.runCleanupHook(hook);
    await this.acknowledgeCancellation(run, version, outcome, effect);
  }

  private async runCleanupHook(
    hook: CleanupHook,
  ): Promise<{ outcome: CleanupOutcome; effect: CancelEffect }> {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const timeout = new Promise<"timed_out">((resolve) => {
      timer = setTimeout(() => resolve("timed_out"), this.cleanupTimeoutMs);
    });
    try {
      const result = await Promise.race([
        Promise.resolve().then(hook),
        timeout,
      ]);
      if (result === "timed_out") {
        return {
          outcome: "timed_out",
          effect: {
            certainty: "unknown",
            evidence: "worker could not determine the effect",
          },
        };
      }
      return {
        outcome: "completed",
        effect: cleanupHookEffect(result),
      };
    } catch {
      return {
        outcome: "failed",
        effect: {
          certainty: "unknown",
          evidence: "worker could not determine the effect",
        },
      };
    } finally {
      if (timer !== undefined) clearTimeout(timer);
    }
  }

  private async acknowledgeCancellation(
    run: RunCancellation,
    version: number,
    outcome: CleanupOutcome,
    effect: CancelEffect,
  ): Promise<void> {
    const lease = run.lease;
    if (lease === undefined) return;
    if (lease.pid !== this.pid) return;
    if (lease.version !== version) return;
    if (!run.beginAck()) return;
    const ack: CancellationAckData = {
      id: run.runId,
      pid: lease.pid,
      version: lease.version,
      effect,
      cleanup: { outcome },
    };
    await sendCancellationAck(this.net, ack);
  }

  private async discoverCancellationAfterLeaseLoss(
    id: string,
    version: number,
  ): Promise<void> {
    const run = this.cancellationRuns.get(this.deliveryKey(id, version));
    if (run === undefined) return;
    if (!run.beginLateDiscovery()) return;
    let found: Awaited<ReturnType<typeof getCancellationForLease>>;
    try {
      found = await getCancellationForLease(this.net, id);
    } catch {
      return;
    }
    if (found === undefined) return;
    const record = found.cancellation;
    if (record.winner !== "canceled") return;
    if (record.lease?.pid !== this.pid) return;
    if (record.lease.version !== version) {
      return;
    }
    run.observe({ record, lease: record.lease });
  }

  private observeParentCanceledFor(
    taskId: string,
    version: number,
    parentId: string,
  ): void {
    this.cancellationRuns
      .get(this.deliveryKey(taskId, version))
      ?.observe({ parentCanceled: true, parentId });
  }

  // Older engines omit the state origin. Only the first segment identifies the root.
  private legacyOrigin(taskId: string): string | undefined {
    const root = taskId.split(".", 1)[0];
    return root && !root.includes("\0") ? workflowOrigin(this.origin, root) : undefined;
  }

  private taskKey(taskId: string, origin?: string): TaskKey {
    if (!this.deliveryNetwork) return taskId as TaskKey;
    const scope = origin ?? this.deliveryNetwork.getStore() ?? this.legacyOrigin(taskId);
    return JSON.stringify([scope, taskId]) as TaskKey;
  }

  private deliveryKey(taskId: string, version: number): DeliveryKey {
    return JSON.stringify([this.taskKey(taskId), version]) as DeliveryKey;
  }

  private async handleExecuteMsg(raw: Uint8Array, generation: number): Promise<void> {
    if (!this.isAccepting(generation)) return;
    let msg: ExecuteMsg;
    try {
      msg = JSON.parse(td.decode(raw)) as ExecuteMsg;
    } catch (err) {
      console.error("[worker] failed to parse execute message:", err);
      return;
    }

    if (msg.kind !== "execute") {
      console.warn("[worker] unexpected message kind:", msg.kind);
      return;
    }

    const { id, version } = msg.data.task;
    if (typeof id !== "string") return;

    if (this.deliveryNetwork) {
      const origin = msg.data.task.origin ?? this.legacyOrigin(id);
      if (!origin || typeof origin !== "string") return;
      return this.deliveryNetwork.run(origin, () => this.admitDelivery(id, version, generation));
    }
    return this.admitDelivery(id, version, generation);
  }

  private async admitDelivery(id: string, version: number, generation: number): Promise<void> {
    const key = this.deliveryKey(id, version);
    if (this.heldDeliveries.has(key)) {
      console.debug(`[worker] duplicate delivery of task ${id} version ${version} dropped`);
      return;
    }
    this.heldDeliveries.add(key);
    const releaseAdmission = await this.acquireAdmission(generation);
    if (!releaseAdmission) {
      this.heldDeliveries.delete(key);
      return;
    }
    try {
      await this.handleDelivery(id, version);
    } finally {
      releaseAdmission();
      this.heldDeliveries.delete(key);
    }
  }

  private async acquireAdmission(generation: number): Promise<(() => void) | undefined> {
    if (!this.isAccepting(generation)) return undefined;
    if (this.runningHandlers < this.maxConcurrency) {
      this.runningHandlers++;
      return this.createAdmissionRelease();
    }

    const admitted = await new Promise<boolean>((resolve) => {
      this.admissionWaiters.push({ generation, resolve });
    });
    if (!admitted || !this.isAccepting(generation)) return undefined;
    this.runningHandlers++;
    return this.createAdmissionRelease();
  }

  private createAdmissionRelease(): () => void {
    let released = false;
    return () => {
      if (released) return;
      released = true;
      this.runningHandlers--;
      this.wakeNextAdmissionWaiter();
    };
  }

  private wakeNextAdmissionWaiter(): void {
    while (this.admissionWaiters.length > 0) {
      const waiter = this.admissionWaiters.shift()!;
      if (!this.isAccepting(waiter.generation)) {
        waiter.resolve(false);
        continue;
      }
      waiter.resolve(true);
      return;
    }
  }

  private async handleDelivery(id: string, version: number): Promise<void> {
    const key = this.taskKey(id);
    if (this.parkedTasks.has(key) || this.parkedDeliveries.has(this.deliveryKey(id, version))) {
      return;
    }
    // 1. Acquire the task.
    let acquireResp: TaskCreateResponse;
    try {
      acquireResp = await this.acquireTask(id, version);
    } catch (err) {
      if (err instanceof VersionMismatchError) {
        this.noteVersionMismatch(id, version);
        return;
      }
      if (this.operationalEvents !== undefined) {
        this.suspendedWaits.delete(this.deliveryKey(id, version));
      }
      if (isUnrecognizedReply(err)) {
        this.attemptCounts.delete(key);
        console.error(`[worker] unrecognized reply acquiring task ${id}; leaving it for reconciliation`);
      } else if (err instanceof LeaseLostError) {
        this.abandon(err);
      } else {
        if (isNotFound(err)) this.attemptCounts.delete(key);
        this.logRequestFailure("error", `[worker] failed to acquire task ${id}:`, err);
      }
      return;
    }

    this.operationalEvents?.emit({ name: "handler_admitted", unit: "count" });
    if (this.operationalEvents !== undefined) {
      const resumed = this.takeWaitLatency(id, version);
      if (resumed !== undefined) this.operationalEvents.emit(resumed);
    }
    let handlerOutcome: WorkerHandlerOutcome = "failed";
    const task = acquireResp.task;
    const cancellationKey = this.deliveryKey(id, task.version);
    const cancellation = new RunCancellation(id, {
      onObserved: (run) => this.observeCancellationRun(run, task.version),
      onCleanupHookRegistered: (run) => {
        const pending = this.startCancellationCleanup(run, task.version);
        this.trackCancellationCleanup(pending);
      },
    });
    this.cancellationRuns.set(cancellationKey, cancellation);
    try {
      // A new acquisition of the same task version must not inherit a block
      // recorded by an earlier delivery.
      this.blockedDeliveries.delete(cancellationKey);
      const promise = acquireResp.promise;
      const preload = acquireResp.preload ?? [];

      const fnName =
        promise.tags["workflow:fn"] ??
        promise.tags["workflow:invoke"] ??
        promise.tags["fn"] ??
        id.split("/")[0] ??
        id;

      const fnVersion = promise.tags["workflow:fn-version"];
      const registered = this.registry.get(fnName, fnVersion);
      if (!registered) {
        console.error(`[worker] no handler registered for "${fnName}"`);
        try {
          await this.fulfillTask(id, task.version, "rejected", {
            headers: { "error": `no handler for "${fnName}"` },
          });
        } catch (err) {
          if (isUnrecognizedReply(err)) {
            this.attemptCounts.delete(key);
            console.error(`[worker] unrecognized reply fulfilling task ${id}; leaving it for reconciliation`);
          } else if (err instanceof LeaseLostError) {
            handlerOutcome = "lost_ownership";
            this.abandon(err, true);
          } else {
            throw err;
          }
        }
        return;
      }

      const envelopePresent =
        task.attemptCount !== undefined || task.policyId !== undefined;
      const durableRetry = envelopePresent
        ? true
        : await this.resolveRetryAccounting();
      if (envelopePresent) this.retryAccountingAvailable = true;
      const retryScope: RetryAttemptScope = durableRetry ? "run-wide" : "worker-local";
      const retryAttempt = durableRetry
        ? (task.attemptCount ?? 0)
        : (this.attemptCounts.get(key) ?? 0);
      if (durableRetry) {
        if (retryAttempt > 0) this.attemptCounts.set(key, retryAttempt);
        else this.attemptCounts.delete(key);
      }

      if (durableRetry) {
        if (task.policyId !== undefined) {
          const policyId = retryPolicyId(registered.retry);
          if (task.policyId !== policyId) {
            const error = new RetryPolicyMismatchError(
              id,
              task.version,
              task.policyId,
              policyId,
            );
            await this.settleRetryPolicyMismatch(id, task.version, error);
            handlerOutcome = "failed";
            return;
          }
        }
      }

      // 3. Start heartbeat.
      this.startHeartbeat(id, task.version, this.ttl);

      try {
        handlerOutcome = await this.runWithInflightMarker(
          id,
          task.version,
          promise,
          registered,
          preload,
          retryAttempt,
          retryScope,
          cancellation,
        );
      } catch (err) {
        if (isProtectionError(err)) {
          handlerOutcome = this.parkProtection(id, task.version, err);
        } else if (isUnrecognizedReply(err)) {
          this.attemptCounts.delete(key);
          console.error(`[worker] unrecognized reply for task ${id}; leaving it for reconciliation`);
        } else if (err instanceof LeaseLostError) {
          handlerOutcome = "lost_ownership";
          this.abandon(err, true);
        } else if (err instanceof TransientError || err instanceof NondeterminismError) {
          this.logRequestFailure(
            "error",
            `[worker] ${err.message} for task ${id}; releasing task`,
            err,
          );
          try {
            await this.releaseTask(id, task.version);
            handlerOutcome = "released";
          } catch (releaseErr) {
            if (isUnrecognizedReply(releaseErr)) {
              this.attemptCounts.delete(key);
              console.error(`[worker] unrecognized reply releasing task ${id}; leaving it for reconciliation`);
            } else if (releaseErr instanceof LeaseLostError) {
              handlerOutcome = "lost_ownership";
              this.abandon(releaseErr, true);
            } else {
              throw releaseErr;
            }
          }
        } else {
          throw err;
        }
      }
    } finally {
      this.stopHeartbeat(id, task.version);
      if (this.cancellationRuns.get(cancellationKey) === cancellation) {
        this.cancellationRuns.delete(cancellationKey);
      }
      this.operationalEvents?.emit({
        name: "handler_finished",
        unit: "count",
        outcome: handlerOutcome,
      });
    }
  }

  private parkProtection(
    taskId: string,
    version: number,
    error: ProtectionError,
  ): WorkerHandlerOutcome {
    const delivery = this.deliveryKey(taskId, version);
    if (!this.parkedDeliveries.has(delivery)) {
      if (this.parkedDeliveries.size >= MAX_PARKED_DELIVERIES) {
        const oldest = this.parkedDeliveries.values().next().value;
        if (oldest !== undefined) this.parkedDeliveries.delete(oldest);
      }
      this.parkedDeliveries.add(delivery);
    }
    const key = this.taskKey(taskId);
    if (!this.parkedTasks.has(key) && this.parkedTasks.size >= MAX_PARKED_TASKS) {
      const oldest = this.parkedTasks.keys().next().value;
      if (oldest !== undefined) this.parkedTasks.delete(oldest);
    }
    this.parkedTasks.set(key, error);
    this.attemptCounts.delete(key);
    console.error(`[worker] ${error.message} for task ${taskId}; parking without retry`);
    return "failed";
  }

  private async runWithInflightMarker(
    taskId: string,
    taskVersion: number,
    promise: DurablePromise,
    registered: RegisteredFn,
    preload: DurablePromise[],
    retryAttempt: number,
    retryScope: RetryAttemptScope,
    cancellation: RunCancellation,
  ): Promise<WorkerHandlerOutcome> {
    const key = this.taskKey(taskId);
    const { last, next } = registered.idempotent
      ? { last: undefined, next: 0 }
      : await this.probeInflightMarkers(taskId);
    if (last?.state === "pending") {
      const interrupted = await encodeFailureWithCodec(
        this.codec,
        new Error("effect interrupted"),
        { promiseId: taskId, field: "value", errorKind: "interrupted" },
        () => interruptedValue(),
      );
      await this.fulfillTask(taskId, taskVersion, "rejected", interrupted);
      await this.settleMarker(last.id);
      this.attemptCounts.delete(key);
      return "failed";
    }

    let decodedArgs: unknown[];
    try {
      this.codec.validateTags?.(promise.tags);
      const decoded = await decodeStoredValueAsync(
        this.codec,
        promise.param,
        taskId,
        "param",
      );
      decodedArgs = Array.isArray(decoded) ? decoded : decoded === undefined ? [] : [decoded];
    } catch (error) {
      if (isProtectionError(error)) throw error;
      if (!(error instanceof ValueDecodeError)) throw error;
      await this.fulfillTask(taskId, taskVersion, "rejected", decodeFailureValue(error));
      this.attemptCounts.delete(key);
      return "failed";
    }

    let args: unknown[];
    try {
      args = validateWorkflowInput(registered.name, registered.validate, decodedArgs);
    } catch (error) {
      if (!(error instanceof WorkflowInputValidationError)) throw error;
      const failure = await encodeFailureWithCodec(
        this.codec,
        error,
        { promiseId: taskId, field: "value", errorKind: "invalid_input" },
        () => invalidInputFailureValue(error),
      );
      await this.fulfillTask(taskId, taskVersion, "rejected", failure);
      this.attemptCounts.delete(key);
      return "failed";
    }

    let preloaded: Map<string, unknown>;
    try {
      preloaded = await decodePreloadedChildren(this.codec, preload);
    } catch (error) {
      if (isProtectionError(error)) throw error;
      if (!(error instanceof ValueDecodeError)) throw error;
      await this.fulfillTask(taskId, taskVersion, "rejected", decodeFailureValue(error));
      this.attemptCounts.delete(key);
      return "failed";
    }

    const run = () =>
      this.runAndDispatch(
        taskId,
        taskVersion,
        promise,
        args,
        registered.fn,
        registered.retry,
        preload,
        preloaded,
        retryAttempt,
        retryScope,
        cancellation,
      );
    if (registered.idempotent) {
      return await run();
    }

    const markerId = `${taskId}.inflight.${next}`;
    const createData: PromiseCreateData = {
      id: markerId,
      timeoutAt: Number.MAX_SAFE_INTEGER,
      param: { headers: {}, data: "" },
      tags: {
        "workflow:parent": taskId,
        "workflow:marker": "inflight",
      },
    };
    try {
      await this.net.send<PromiseCreateData, unknown>({
        kind: "promise.create",
        head: { corrId: "", version: "" },
        data: createData,
      });
    } catch (err) {
      if (isUnrecognizedReply(err)) throw err;
      const mapped = mapCancellationError(err, "promise.create", {
        parentId: taskId,
      });
      if (mapped instanceof ParentCanceledError) {
        this.observeParentCanceledFor(taskId, taskVersion, mapped.parentId);
        throw mapped;
      }
      throw new InflightMarkerError(markerId, err);
    }
    const outcome = await run();
    await this.settleMarker(markerId);
    return outcome;
  }

  private async probeInflightMarkers(
    taskId: string,
  ): Promise<{ last: DurablePromise | undefined; next: number }> {
    let last: DurablePromise | undefined;
    let next = 0;
    while (true) {
      const env: RequestEnvelope<{ id: string }> = {
        kind: "promise.get",
        head: { corrId: "", version: "" },
        data: { id: `${taskId}.inflight.${next}` },
      };
      try {
        const resp = await this.net.send<{ id: string }, { promise: DurablePromise }>(env);
        last = resp.data.promise;
        next++;
      } catch (err) {
        if (isUnrecognizedReply(err)) throw err;
        if (isNotFound(err)) return { last, next };
        if (statusOf(err) !== undefined && !isInfrastructureError(err)) throw err;
        throw new InflightMarkerError(`${taskId}.inflight.${next}`, err);
      }
    }
  }

  private observeHeartbeatCancellations(
    taskId: string,
    version: number,
    rawNotices: unknown[] | undefined,
  ): void {
    if (!Array.isArray(rawNotices)) return;
    const run = this.cancellationRuns.get(this.deliveryKey(taskId, version));
    if (run === undefined) return;
    for (const raw of rawNotices) {
      const notice = parseCancellationNotice(raw);
      if (notice.id !== taskId) continue;
      if (notice.lease?.pid !== this.pid) continue;
      if (notice.lease.version !== version) {
        continue;
      }
      run.observe({ notice, lease: notice.lease });
    }
  }

  private async settleMarker(markerId: string): Promise<void> {
    const env: RequestEnvelope<PromiseSettleData> = {
      kind: "promise.settle",
      head: { corrId: "", version: "" },
      data: { id: markerId, state: "resolved", value: {} },
    };
    try {
      await this.net.send(env);
    } catch (err) {
      if (isUnrecognizedReply(err)) throw err;
      // Already settled.
    }
  }

  private async encodeApplicationFailure(
    taskId: string,
    result: unknown,
    detached: boolean,
  ): Promise<Value> {
    try {
      return await encodeFailureWithCodec(
        this.codec,
        failureInputForEncoding(result),
        {
          promiseId: taskId,
          field: "value",
          errorKind: result instanceof PayloadTooLargeError
            ? "payload_too_large"
            : "application",
        },
        () => workerFailureValue(result),
      );
    } catch (error) {
      if (!detached || !isProtectionError(error)) throw error;
      const redacted = {
        name: "ProtectionError",
        message: "detached child failure could not be encoded",
      };
      return encodeFailureWithCodec(
        this.codec,
        redacted,
        {
          promiseId: taskId,
          field: "value",
          errorKind: "protection_failed",
        },
        () => ({ headers: { [ERROR_HEADER]: "protection_failed" } }),
      );
    }
  }

  private async runAndDispatch(
    taskId: string,
    taskVersion: number,
    promise: DurablePromise,
    args: unknown[],
    fn: (...args: unknown[]) => unknown,
    retry: RetryPolicy,
    preload: DurablePromise[],
    preloaded: Map<string, unknown>,
    retryAttempt: number,
    retryScope: RetryAttemptScope,
    cancellation: RunCancellation,
  ): Promise<WorkerHandlerOutcome> {
    const key = this.taskKey(taskId);
    const isDetachedChild = (): boolean =>
      promise.tags["workflow:parent"] !== undefined &&
      promise.tags["workflow:scope"] === "global" &&
      /\.d\d+$/.test(promise.id);

    const observeReplay = this.operationalEvents === undefined
      ? undefined
      : (observation: ReplayObservation): void => {
          this.operationalEvents?.emit({
            name: "replay_performed",
            unit: "count",
            recordedSteps: observation.recordedSteps,
            matched: observation.matched,
          });
        };
    if (isGeneratorFunction(fn)) {
      let currentPreload = preload;
      let currentPreloaded = preloaded;
      const capabilityOptions = this.coroutineCapabilities();
      let result: unknown;
      let errored = false;
      let settledByCompensation = false;

      while (true) {
        const ctx = new Context({
          corrId: taskId,
          attempt: retryAttempt,
          retryAttempt,
          retryAttemptScope: retryScope,
          network: this.net,
          codec: this.codec,
          pid: this.pid,
          ttl: this.ttl,
          group: this.group,
          registry: this.registry,
          parentTimeout: promise.timeoutAt,
          cancellation,
        });
        const gen = (fn as (ctx: Context, ...args: unknown[]) => Generator<Effect, unknown, unknown>)(ctx, ...args);
        let coroutineResult: CoroutineResult;
        try {
          coroutineResult = await runCoroutine(taskId, gen, {
            network: this.net,
            codec: this.codec,
            pid: this.pid,
            ttl: this.ttl,
            group: this.group,
            registry: this.registry,
            preload: currentPreload,
            preloaded: currentPreloaded,
            observeReplay,
            taskId,
            taskVersion,
            cancellation,
            onParentCanceled: (parentId) =>
              this.observeParentCanceledFor(taskId, taskVersion, parentId),
            ...capabilityOptions,
          });
        } catch (error) {
          if (isProtectionError(error)) throw error;
          if (!(error instanceof ValueDecodeError)) throw error;
          await this.fulfillTask(taskId, taskVersion, "rejected", decodeFailureValue(error));
          this.attemptCounts.delete(key);
          return "failed";
        }

        if (coroutineResult.type === "suspended") {
          if (coroutineResult.alreadySuspended === true) {
            return "suspended";
          }
          const waitStartedAt = this.operationalEvents === undefined
            ? 0
            : performance.now();
          const onCommitted = this.operationalEvents === undefined
            ? undefined
            : () => this.rememberSuspension(taskId, taskVersion);
          let suspension: Awaited<ReturnType<typeof sendTaskSuspendObserved>>;
          try {
            suspension = await sendTaskSuspendObserved(
              taskId,
              taskVersion,
              coroutineResult.awaiting,
              this.net,
              onCommitted,
            );
          } catch (error) {
            if (isLeaseConflict(error)) {
              await this.discoverCancellationAfterLeaseLoss(taskId, taskVersion);
            }
            throw error;
          }
          if (this.operationalEvents !== undefined) {
            if (suspension.shouldResume) {
              this.operationalEvents.emit({
                name: "wait_latency",
                unit: "ms",
                waitMs: elapsedMs(waitStartedAt),
                resume: "immediate",
              });
            }
          }
          if (!suspension.shouldResume) return "suspended";
          currentPreload = suspension.preload ?? [];
          try {
            currentPreloaded = await decodePreloadedChildren(this.codec, currentPreload);
          } catch (error) {
            if (isProtectionError(error)) throw error;
            if (!(error instanceof ValueDecodeError)) throw error;
            await this.fulfillTask(taskId, taskVersion, "rejected", decodeFailureValue(error));
            this.attemptCounts.delete(key);
            return "failed";
          }
          continue;
        }

        if (coroutineResult.type === "error") {
          if (coroutineResult.settledByCompensation === true) {
            this.attemptCounts.delete(key);
            errored = true;
            result = coroutineResult.error;
            settledByCompensation = true;
            break;
          }
          if (coroutineResult.error instanceof PayloadTooLargeError) {
            this.attemptCounts.delete(key);
            errored = true;
            result = coroutineResult.error;
            break;
          }
          const nextAttempt = retryAttempt + 1;
          const nextDelay = retry.nextDelayMs(nextAttempt);
          if (nextDelay === null) {
            this.attemptCounts.delete(key);
            errored = true;
            result = coroutineResult.error;
            break;
          }
          const outcome = await this.releaseApplicationRetry(
            taskId,
            taskVersion,
            retry,
            retryAttempt,
            nextDelay,
            coroutineResult.error,
            retryScope,
          );
          if (outcome === "failed") return "failed";
          return "released";
        }

        if (coroutineResult.settledByCompensation === true) {
          settledByCompensation = true;
        }
        this.attemptCounts.delete(key);
        result = coroutineResult.value;
        break;
      }

      if (settledByCompensation) {
        return errored ? "failed" : "completed";
      }

      const state = errored ? "rejected" : "resolved";
      const detached = isDetachedChild();
      const encodedResult = state === "resolved"
        ? await encodeWithCodec(this.codec, result, {
            promiseId: taskId,
            field: "value",
            outcome: "resolved",
          })
        : await this.encodeApplicationFailure(taskId, result, detached);
      let payloadRejected: boolean;
      try {
        payloadRejected = await this.fulfillTask(
          taskId,
          taskVersion,
          state,
          encodedResult,
        );
      } catch (error) {
        if (error instanceof CompensationOpenError) return "failed";
        throw error;
      }
      if (payloadRejected) return "failed";
      return errored ? "failed" : "completed";
    }

    const ctx = new Context({
      corrId: taskId,
      attempt: retryAttempt,
      retryAttempt,
      retryAttemptScope: retryScope,
      network: this.net,
      codec: this.codec,
      pid: this.pid,
      ttl: this.ttl,
      group: this.group,
      registry: this.registry,
      parentTimeout: promise.timeoutAt,
      cancellation,
    });

    let result: unknown;
    let errored = false;
    const delay = retry.nextDelayMs(retryAttempt);
    if (delay === null) {
      this.attemptCounts.delete(key);
      errored = true;
      result = new Error(`Function exhausted retry attempts after ${retryAttempt} attempt(s)`);
    } else {
      try {
        result = await Promise.resolve(fn(ctx, ...args));
        this.attemptCounts.delete(key);
        errored = false;
      } catch (err) {
        if (err instanceof PayloadTooLargeError) {
          this.attemptCounts.delete(key);
          errored = true;
          result = err;
        } else {
          const nextAttempt = retryAttempt + 1;
          const nextDelay = retry.nextDelayMs(nextAttempt);
          if (nextDelay === null) {
            this.attemptCounts.delete(key);
            errored = true;
            result = err;
          } else {
            const outcome = await this.releaseApplicationRetry(
              taskId,
              taskVersion,
              retry,
              retryAttempt,
              nextDelay,
              err,
              retryScope,
            );
            if (outcome === "failed") return "failed";
            return "released";
          }
        }
      }
    }

    const state = errored ? "rejected" : "resolved";
    const detached = isDetachedChild();
    const encodedResult = state === "resolved"
      ? await encodeWithCodec(this.codec, result, {
          promiseId: taskId,
          field: "value",
          outcome: "resolved",
        })
      : await this.encodeApplicationFailure(taskId, result, detached);
    let payloadRejected: boolean;
    try {
      payloadRejected = await this.fulfillTask(
        taskId,
        taskVersion,
        state,
        encodedResult,
      );
    } catch (error) {
      if (error instanceof CompensationOpenError) return "failed";
      throw error;
    }
    if (payloadRejected) return "failed";
    return errored ? "failed" : "completed";
  }

  private async resolveRetryAccounting(): Promise<boolean> {
    if (this.retryAccountingAvailable !== undefined) {
      return this.retryAccountingAvailable;
    }
    this.retryAccountingDiscovery ??= this.discoverRetryAccounting().finally(() => {
      this.retryAccountingDiscovery = undefined;
    });
    return this.retryAccountingDiscovery;
  }

  private async discoverRetryAccounting(): Promise<boolean> {
    if (this.engineInfoValue !== undefined) {
      const available = this.engineInfoValue.capabilities.includes(
        RETRY_ACCOUNTING_CAPABILITY,
      );
      this.retryAccountingAvailable = available;
      return available;
    }
    const network = this.network;
    if (network instanceof LocalNetwork) {
      const available = network.capabilities.taskRetryAccounting;
      this.retryAccountingAvailable = available;
      return available;
    }
    if (!(network instanceof NatsNetwork)) {
      this.retryAccountingAvailable = false;
      return false;
    }
    try {
      const info = await discoverEngine(this.net, {
        transport: "nats",
        retry: this.discoveryRetry,
      });
      this.engineInfoValue = info;
      const available = info.capabilities.includes(RETRY_ACCOUNTING_CAPABILITY);
      this.retryAccountingAvailable = available;
      return available;
    } catch {
      this.retryAccountingAvailable = false;
      return false;
    }
  }

  private async releaseApplicationRetry(
    taskId: string,
    taskVersion: number,
    retry: RetryPolicy,
    retryAttempt: number,
    nextDelay: number,
    error: unknown,
    retryScope: RetryAttemptScope,
  ): Promise<"released" | "failed"> {
    const nextAttempt = retryAttempt + 1;
    this.attemptCounts.set(this.taskKey(taskId), nextAttempt);
    const durable = retryScope === "run-wide" || (await this.resolveRetryAccounting());
    if (!durable) {
      console.warn(
        `[worker] task ${taskId} attempt ${nextAttempt} failed, releasing for re-delivery in ${nextDelay}ms`,
      );
      await sleep(nextDelay);
      await this.releaseTask(taskId, taskVersion);
      return "released";
    }

    const decision: TaskRetryDecision = {
      policyId: retryPolicyId(retry),
      failureClass: classifyRetryFailure(error),
      retryAfter: retryAfterMs(nextDelay),
    };
    console.warn(
      `[worker] task ${taskId} attempt ${nextAttempt} failed, committing retry in ${decision.retryAfter}ms`,
    );
    try {
      await this.releaseTask(taskId, taskVersion, decision);
      return "released";
    } catch (releaseError) {
      if (!(releaseError instanceof RetryPolicyMismatchError)) throw releaseError;
      await this.settleRetryPolicyMismatch(taskId, taskVersion, releaseError);
      return "failed";
    }
  }

  private async settleRetryPolicyMismatch(
    taskId: string,
    taskVersion: number,
    error: RetryPolicyMismatchError,
  ): Promise<void> {
    this.attemptCounts.delete(this.taskKey(taskId));
    console.error(`[worker] ${error.message}; rejecting task`);
    const failure = await encodeFailureWithCodec(
      this.codec,
      error,
      { promiseId: taskId, field: "value", errorKind: "retry_policy_mismatch" },
      () => retryPolicyMismatchValue(error),
    );
    await this.fulfillTask(taskId, taskVersion, "rejected", failure);
  }

  private rememberSuspension(taskId: string, taskVersion: number): void {
    const key = this.deliveryKey(taskId, taskVersion);
    if (this.suspendedWaits.has(key)) {
      this.suspendedWaits.delete(key);
    } else if (this.suspendedWaits.size >= MAX_SUSPENSION_TRACKERS) {
      const oldest = this.suspendedWaits.keys().next().value;
      if (oldest !== undefined) this.suspendedWaits.delete(oldest);
    }
    this.suspendedWaits.set(key, performance.now());
  }

  private takeWaitLatency(
    taskId: string,
    version: number,
  ): Extract<WorkerOperationalEvent, { name: "wait_latency" }> | undefined {
    const key = this.deliveryKey(taskId, version);
    const suspendedAt = this.suspendedWaits.get(key);
    if (suspendedAt === undefined) return undefined;
    this.suspendedWaits.delete(key);
    return {
      name: "wait_latency",
      unit: "ms",
      waitMs: elapsedMs(suspendedAt),
      resume: "redelivery",
    };
  }

  private abandon(err: LeaseLostError, operatorVisible = false): void {
    this.operationalEvents?.emit({
      name: "ownership_lost",
      unit: "count",
      reason: "lease_conflict",
    });
    const message =
      `[worker] task ownership lost task_id=${err.taskId} version=${err.version}; ` +
      "abandoning without release or retry";
    if (operatorVisible) console.warn(message);
    else console.debug(message);
    this.attemptCounts.delete(this.taskKey(err.taskId));
  }

  private noteVersionMismatch(taskId: string, version: number): void {
    const key = this.deliveryKey(taskId, version);
    if (this.versionMismatchLogs.has(key)) return;
    if (this.versionMismatchLogs.size >= MAX_VERSION_MISMATCH_LOGS) {
      const oldest = this.versionMismatchLogs.keys().next().value;
      if (oldest !== undefined) this.versionMismatchLogs.delete(oldest);
    }
    this.versionMismatchLogs.add(key);
    console.debug(
      `[worker] task ${taskId} version ${version} is not served by this worker; leaving it pending`,
    );
  }

  private async acquireTask(id: string, version: number): Promise<TaskCreateResponse> {
    const data: TaskAcquireData = {
      id,
      version,
      pid: this.pid,
      ttl: this.ttl,
      ...(this.declaration.length > 0 ? { declaration: this.declaration } : {}),
    };

    const env: RequestEnvelope<TaskAcquireData> = {
      kind: "task.acquire",
      head: { corrId: "", version: "" },
      data,
    };

    try {
      const resp = await this.net.send<TaskAcquireData, TaskCreateResponse>(env);
      return resp.data;
    } catch (err) {
      if (isUnrecognizedReply(err)) throw err;
      if (isVersionMismatch(err)) throw new VersionMismatchError(id, version, err);
      if (isLeaseConflict(err)) {
        await this.discoverCancellationAfterLeaseLoss(id, version);
        throw new LeaseLostError(id, version, err);
      }
      throw err;
    }
  }

  private async fulfillTask(
    id: string,
    version: number,
    state: "resolved" | "rejected",
    value: Value,
  ): Promise<boolean> {
    const key = this.deliveryKey(id, version);
    const blocked = this.blockedDeliveries.get(key);
    if (blocked !== undefined) {
      this.blockedDeliveries.delete(key);
      if (blocked instanceof LeaseLostError) {
        await this.discoverCancellationAfterLeaseLoss(id, version);
      }
      throw blocked;
    }

    // task.fulfill.action must be a full RequestEnvelope<PromiseSettleData>.
    const data: TaskFulfillData = {
      id,
      version,
      action: {
        kind: "promise.settle",
        head: { corrId: "", version: VERSION },
        data: { id, state, value },
      },
    };
    const env: RequestEnvelope<TaskFulfillData> = {
      kind: "task.fulfill",
      head: { corrId: "", version: "" },
      data,
    };
    try {
      await this.net.send(env);
      return false;
    } catch (err) {
      if (isUnrecognizedReply(err)) throw err;
      const compensationError = mapCompensationError(err, "task.fulfill");
      if (compensationError !== undefined) throw compensationError;
      if (isLeaseConflict(err)) {
        await this.discoverCancellationAfterLeaseLoss(id, version);
        throw new LeaseLostError(id, version, err);
      }
      if (err instanceof PayloadTooLargeError) {
        await this.fulfillPayloadTooLarge(id, version, err);
        return true;
      }
      throw new TransientError(`task fulfillment failed for ${id}`, id, err);
    }
  }

  private async fulfillPayloadTooLarge(
    id: string,
    version: number,
    error: PayloadTooLargeError,
  ): Promise<void> {
    const failure = await encodeFailureWithCodec(
      this.codec,
      error,
      { promiseId: id, field: "value", errorKind: "payload_too_large" },
      () => payloadTooLargeFailureValue(error),
    );
    const data: TaskFulfillData = {
      id,
      version,
      action: {
        kind: "promise.settle",
        head: { corrId: "", version: VERSION },
        data: { id, state: "rejected", value: failure },
      },
    };
    const env: RequestEnvelope<TaskFulfillData> = {
      kind: "task.fulfill",
      head: { corrId: "", version: "" },
      data,
    };
    try {
      await this.net.send(env);
    } catch (err) {
      if (isUnrecognizedReply(err)) throw err;
      const compensationError = mapCompensationError(err, "task.fulfill");
      if (compensationError !== undefined) throw compensationError;
      if (isLeaseConflict(err)) {
        await this.discoverCancellationAfterLeaseLoss(id, version);
        throw new LeaseLostError(id, version, err);
      }
      if (err instanceof PayloadTooLargeError) throw err;
      throw new TransientError(`task payload refusal settlement failed for ${id}`, id, err);
    }
  }

  private async releaseTask(
    id: string,
    version: number,
    retry?: TaskRetryDecision,
  ): Promise<void> {
    const key = this.deliveryKey(id, version);
    const blocked = this.blockedDeliveries.get(key);
    if (blocked !== undefined) {
      this.blockedDeliveries.delete(key);
      if (blocked instanceof LeaseLostError) {
        await this.discoverCancellationAfterLeaseLoss(id, version);
      }
      throw blocked;
    }

    const data: TaskReleaseData = {
      id,
      version,
      ...(retry !== undefined ? { retry } : {}),
    };
    const env: RequestEnvelope<TaskReleaseData> = {
      kind: "task.release",
      head: { corrId: "", version: "" },
      data,
    };
    try {
      await this.net.send(env);
    } catch (err) {
      if (isUnrecognizedReply(err)) throw err;
      if (retry !== undefined) {
        if (isRetryPolicyMismatch(err)) {
          const ids = retryPolicyMismatchIds(err);
          throw new RetryPolicyMismatchError(
            id,
            version,
            ids.expectedPolicyId,
            ids.providedPolicyId ?? retry.policyId,
            err,
          );
        }
      }
      if (isLeaseConflict(err)) {
        await this.discoverCancellationAfterLeaseLoss(id, version);
        throw new LeaseLostError(id, version, err);
      }
    }
  }
}

function cleanupHookEffect(result: unknown): CancelEffect {
  if (typeof result !== "object") {
    return { certainty: "unknown", evidence: "worker could not determine the effect" };
  }
  if (result === null) {
    return { certainty: "unknown", evidence: "worker could not determine the effect" };
  }
  const certainty = (result as { certainty?: unknown }).certainty;
  if (
    certainty === "none" ||
    certainty === "completed" ||
    certainty === "unknown"
  ) {
    const evidence = (result as { evidence?: unknown }).evidence;
    return {
      certainty,
      ...(typeof evidence === "string" ? { evidence } : {}),
    };
  }
  return {
    certainty: "unknown",
    evidence: "worker could not determine the effect",
  };
}

function elapsedMs(startedAt: number): number {
  return Math.round(performance.now() - startedAt);
}

function sleep(ms: number): Promise<void> {
  return ms > 0 ? new Promise((resolve) => setTimeout(resolve, ms)) : Promise.resolve();
}

function workerFailureValue(result: unknown): Value {
  if (result instanceof PayloadTooLargeError) {
    return payloadTooLargeFailureValue(result);
  }
  return {
    headers: {
      error: JSON.stringify(result instanceof Error ? { message: result.message } : result),
    },
  };
}

function failureInputForEncoding(result: unknown): unknown {
  return result instanceof ProtectedFailureError ? result.reason : result;
}

function isGeneratorFunction(fn: unknown): boolean {
  if (typeof fn !== "function") return false;
  const ctor = fn.constructor;
  if (!ctor) return false;
  const name = (ctor as { name?: string }).name ?? "";
  return name === "GeneratorFunction" || name === "AsyncGeneratorFunction";
}

function normalizeMaxConcurrency(value: number | undefined): number {
  if (value === undefined) return DEFAULT_MAX_CONCURRENCY;
  if (!Number.isInteger(value) || value < 1) {
    throw new RangeError("Worker maxConcurrency must be a positive integer");
  }
  return value;
}

function normalizeCapabilities(
  value: Iterable<string> | undefined,
  option: string,
): ReadonlySet<string> {
  if (value === undefined) return new Set();
  const capabilities = new Set<string>();
  for (const capability of value) {
    if (typeof capability !== "string" || capability.length === 0) {
      throw new TypeError(`Worker ${option} must contain non-empty strings`);
    }
    capabilities.add(capability);
  }
  return capabilities;
}

function normalizeDiscoveryTimeout(value: number | undefined): number | undefined {
  if (value === undefined) return undefined;
  if (!Number.isFinite(value) || value < 0) {
    throw new RangeError("Worker discoveryTimeoutMs must be a finite non-negative number");
  }
  return Math.floor(value);
}

function normalizeCleanupTimeout(value: number | undefined): number {
  if (value === undefined) return DEFAULT_CLEANUP_TIMEOUT_MS;
  if (!Number.isFinite(value) || value < 0) {
    throw new RangeError("Worker cleanupTimeoutMs must be a finite non-negative number");
  }
  return Math.floor(value);
}

function startAbortReason(signal: AbortSignal): unknown {
  if (signal.reason !== undefined) return signal.reason;
  const error = new Error("worker start cancelled by caller");
  error.name = "AbortError";
  return error;
}

function observeNetwork(
  inner: Network,
  onResult: (
    reached: boolean,
    countsAsFirst: boolean,
    operation: string,
    error?: unknown,
  ) => void,
): Network {
  const observe = <R,>(
    promise: Promise<ResponseEnvelope<R>>,
    countsAsFirst: boolean,
    operation: string,
  ): Promise<ResponseEnvelope<R>> =>
    promise.then(
      (response) => {
        onResult(true, countsAsFirst, operation);
        return response;
      },
      (error: unknown) => {
        if (!isAbortError(error)) {
          onResult(errorReachedEngine(error), countsAsFirst, operation, error);
        }
        throw error;
      },
    );

  const network: Network = {
    send: (env, options) => observe(inner.send(env, options), true, env.kind),
    subscribe: (subject, cb, options) => inner.subscribe(subject, cb, options),
    publish: (subject, data) => inner.publish(subject, data),
    close: () => inner.close(),
    ...(inner.now ? { now: () => inner.now!() } : {}),
    ...(inner.onStatus ? { onStatus: (listener) => inner.onStatus!(listener) } : {}),
  };
  return network;
}

// Statuses that describe the path to the engine rather than the request:
// a gateway or the engine itself failing, credentials refused, a timeout, or
// throttling. A worker seeing these cannot rely on its next request.
const REQUEST_PATH_FAILURE_STATUSES: ReadonlySet<number> = new Set([401, 403, 408, 429]);

function errorReachedEngine(error: unknown): boolean {
  const status = isUnrecognizedReply(error) ? error.status : statusOf(error);
  if (status === undefined) return false;
  if (status < 200 || status >= 500) return false;
  return !REQUEST_PATH_FAILURE_STATUSES.has(status);
}

function isAbortError(error: unknown): boolean {
  return error instanceof Error && error.name === "AbortError";
}

function normalizeRequestOperation(operation: string): RequestFailureOperation {
  return REQUEST_FAILURE_OPERATION_SET.has(operation)
    ? operation as RequestFailureOperation
    : "other";
}

function formatFailureCounts(failures: ReadonlyMap<string, number>): string {
  if (failures.size === 0) return "none";
  return [...failures.entries()]
    .sort(([left], [right]) => left.localeCompare(right))
    .map(([operation, count]) => `${operation}:${count}`)
    .join(",");
}

function jitteredCeiling(ceiling: number): number {
  const minimum = Math.ceil(ceiling / 2);
  return ceiling - Math.floor(Math.random() * (ceiling - minimum + 1));
}

function isRequestTransportFailure(error: unknown): boolean {
  const cause = error instanceof TransientError ? error.cause : error;
  if (cause instanceof PayloadTooLargeError) return false;
  if (isUnrecognizedReply(cause)) return false;
  if (cause instanceof NetworkError) return true;
  const status = statusOf(cause);
  if (status === undefined) return false;
  if (status === 0 || status >= 500) return true;
  return REQUEST_PATH_FAILURE_STATUSES.has(status);
}

function classifyTransportFailure(error: unknown): TransportFailureReason {
  const cause = error instanceof TransientError ? error.cause : error;
  if (cause instanceof NetworkError) {
    const code = nestedErrorCode(cause);
    if (code === "ECONNREFUSED" || cause.message.includes("ECONNREFUSED")) {
      return "connection_refused";
    }
    if (
      code === "ETIMEDOUT" ||
      /timed out|timeout/i.test(cause.message)
    ) {
      return "timeout";
    }
    return "connection_error";
  }
  const status = statusOf(cause);
  if (status === 408) return "timeout";
  if (status === 503) return "status_503";
  if (status !== undefined && status >= 500) return "status_5xx";
  return "other";
}

function nestedErrorCode(error: unknown): string | undefined {
  let current = error;
  for (let depth = 0; depth < 5; depth++) {
    if (typeof current !== "object" || current === null) return undefined;
    const code = (current as { code?: unknown }).code;
    if (typeof code === "string") return code;
    current = (current as { cause?: unknown }).cause;
  }
  return undefined;
}
