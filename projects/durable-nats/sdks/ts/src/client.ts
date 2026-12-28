/**
 * Main durable-nats client.
 *
 * Usage (networked):
 *   const client = await Client.connect({
 *     natsUrl: "nats://127.0.0.1:4222",
 *     httpUrl: "http://127.0.0.1:8080",
 *     group: "my-workers",
 *   });
 *   const handle = await client.workflows.start("my-id", "my-fn", [arg1, arg2]);
 *   const result = await handle.result();
 *   await client.close();
 *
 * Usage (local/in-process):
 *   const client = Client.local({ group: "test" });
 *   client.register("greet", async (ctx, name) => `hello, ${name}`);
 *   const handle = await client.workflows.start("greet-world", "greet", ["world"]);
 *   const result = await handle.result();
 */

import { createHash } from "node:crypto";
import {
  LocalNetwork,
  deliverySubject,
  forOrigin,
  workflowOrigin,
  workerSubject,
  type LocalNetworkResourceCounts,
} from "./network.js";
import type { Network } from "./network.js";
import {
  ConnectNetwork,
  type ConnectNetworkResourceCounts,
} from "./connectNetwork.js";
import {
  ProtectedCodec,
  decodeWithCodec,
  defaultCodec,
  encodeFailureWithCodec,
  encodeWithCodec,
  isProtectedCodec,
  type Codec,
} from "./codec.js";
import type { Context } from "./context.js";
import { FunctionRegistry, type RegisteredFn, type RegisterOptions } from "./registry.js";
import { Never } from "./retry.js";
import {
  InterruptedError,
  NondeterminismError,
  PayloadTooLargeError,
  ProtectedFailureError,
  ResultWaitTimeoutError,
  TransientError,
  ValueDecodeError,
  WorkflowInputValidationError,
  decodeFailureValue,
  decodeStoredValueAsync,
  invalidInputFailureValue,
  isInfrastructureError,
  isInterruptedValue,
  isProtectionError,
  isProtectedFailure,
  isUnrecognizedReply,
  payloadTooLargeFailureValue,
  payloadTooLargeFromValue,
  payloadTooLargeFromProtectedFailure,
  statusOf,
} from "./errors.js";
import {
  isWorkflowDefinition,
  validateWorkflowInput,
  type WorkflowDefinition,
  type WorkflowHandler,
} from "./definition.js";
import {
  CancellationNamespace,
  type CancelRunOptions,
  type CancelRunResult,
  type CancellationReadResult,
  type ReconcileCancellationOptions,
  type ReconcileOutcome,
} from "./cancellation.js";
import {
  mapCancellationError,
  mapCompensationError,
  ParentCanceledError,
} from "./errors.js";
import {
  CompensationNamespace,
  type BeginCompensationOptions,
  type CompensationBeginResult,
  type CompensationReadResult,
  type CompensationResolutionResult,
  type OpenCompensationInterventionOptions,
  type ReportCompensationActionOptions,
  type ResolveCompensationOptions,
} from "./compensation.js";
import { parseRunInspection, type RunInspection } from "./inspection.js";
import { discoverEngine, type EngineDiscoveryOptions } from "./engineDiscovery.js";
import { ScheduleNamespace } from "./schedules.js";
import { ActorClient, ActorWorker, type ActorWorkerOptions } from "./actors.js";
import { WaitNamespace } from "./waits.js";
import { SignalNamespace } from "./signals.js";
import {
  ObjectHandle,
  type ObjectDefinition,
  type ExclusiveObjectHandlers,
  type ObjectHandlers,
  type ObjectViews,
} from "./objects.js";
import {
  ERROR_HEADER,
  PayloadProtection,
  isEmptyValue,
  isLifecycleSettlement,
  redactValue,
  type PayloadProtectionOptions,
} from "./protection.js";
import type { TraceCollector } from "./trace.js";
import { noOpTrace } from "./trace.js";
import type {
  DurablePromise,
  EngineInfo,
  PromiseCreateData,
  PromiseSettleData,
  RequestEnvelope,
  Value,
} from "./wire.js";
import { validateFunctionVersion } from "./wire.js";

// ---- ConnectOptions ----

export interface ConnectOptions {
  /** NATS server URL. Used for work delivery (execute/unblock subscriptions) and debug.* requests. */
  natsUrl: string;
  /** Base URL for the Connect-RPC HTTP gateway, e.g. "http://127.0.0.1:8080". All requests go over HTTP. */
  httpUrl: string;
  /** Worker group name (used to route execute messages). */
  group: string;
  /** Process ID for task ownership. Defaults to a random string. */
  pid?: string;
  /** Custom codec for encoding/decoding promise data. */
  codec?: Codec;
  /** Protected-origin configuration. Overrides a custom clear codec. */
  payloadProtection?: PayloadProtection | PayloadProtectionOptions;
  /** Origin identifier for this client. Defaults to group. */
  origin?: string;
  /** Optional trace collector for observability. Defaults to no-op. */
  trace?: TraceCollector;
  /** Elapsed-time budget for one Connect-RPC request, including response-body reads. */
  requestTimeoutMs?: number;
  /**
   * Maximum encoded HTTP request body bytes. Defaults to the engine's 4 MiB
   * body limit. Set a larger value only when the server is configured higher.
   */
  httpBodyLimitBytes?: number;
}

export interface LocalOptions {
  /** Worker group name. */
  group?: string;
  /** Custom codec. */
  codec?: Codec;
  /** Protected-origin configuration. Overrides a custom clear codec. */
  payloadProtection?: PayloadProtection | PayloadProtectionOptions;
  /** Optional trace collector for observability. Defaults to no-op. */
  trace?: TraceCollector;
  /** Maximum serialized local state bytes. Defaults to the engine's state budget. */
  payloadLimitBytes?: number;
}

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

function transportOrigin(network: Network): string | undefined {
  let current: unknown = network;
  for (let depth = 0; depth < 4 && typeof current === "object" && current !== null; depth++) {
    const record = current as Record<string, unknown>;
    if (typeof record["origin"] === "string") return record["origin"];
    if (typeof record["_origin"] === "string") return record["_origin"];
    current = record["_inner"] ?? record["inner"];
  }
  return undefined;
}

function assertTransportOrigin(network: Network, configuredOrigin: string): void {
  const exposed = transportOrigin(network);
  if (exposed !== undefined && exposed !== configuredOrigin) {
    throw new TypeError(
      `transport origin ${JSON.stringify(exposed)} does not match configured protection origin ${JSON.stringify(configuredOrigin)}`,
    );
  }
}

function clientFailureInput(codec: Codec, error: unknown): unknown {
  if (isProtectedCodec(codec)) return error;
  return error instanceof Error ? { message: error.message } : error;
}

// ---- Handle ----

const POLL_INTERVAL_MS = 500;
const MAX_POLL_ATTEMPTS = 120;
const RESULT_WAIT_MS = MAX_POLL_ATTEMPTS * POLL_INTERVAL_MS;
const INSPECT_WAIT_MS = 30_000;

interface WaitResourceState {
  readonly scope: string;
  activeResultWaits: number;
  resultWaitTimers: number;
  pollTimers: number;
  inspectTimers: number;
  listenerSubscriptions: number;
}

const waitStates = new WeakMap<PromiseNamespace, WaitResourceState>();

function waitState(promises: PromiseNamespace): WaitResourceState {
  let state = waitStates.get(promises);
  if (state === undefined) {
    state = {
      scope: randomHex(16),
      activeResultWaits: 0,
      resultWaitTimers: 0,
      pollTimers: 0,
      inspectTimers: 0,
      listenerSubscriptions: 0,
    };
    waitStates.set(promises, state);
  }
  return state;
}

/** Test-only snapshot of caller-side waits owned by one promise namespace. */
export interface PromiseNamespaceResourceCounts {
  readonly activeResultWaits: number;
  readonly resultWaitTimers: number;
  readonly pollTimers: number;
  readonly inspectTimers: number;
  readonly listenerSubscriptions: number;
}

/** Test-only snapshot of a client's process-side resources. */
export interface ClientResourceCounts {
  readonly activeLocalRuns: number;
  readonly waits: PromiseNamespaceResourceCounts;
  readonly network: LocalNetworkResourceCounts | ConnectNetworkResourceCounts | undefined;
}

interface ResultWaitFailure {
  firstError: unknown;
}

export interface ResultWaitOptions {
  /** Delay between authoritative reads when no completion arrives. Defaults to 500 ms. */
  pollIntervalMs?: number;
  /** Total caller-side wait budget. Defaults to 60 seconds. */
  timeoutMs?: number;
  /** Cancels only the local wait. The durable run is not changed. */
  signal?: AbortSignal;
}

export interface WorkflowStartOptions {
  /** Deployment function version. Omit for the legacy function name. */
  version?: string | undefined;
}

export interface RunOptions {
  timeoutAt?: number;
  /** Deployment function version. Omit for the legacy function name. */
  version?: string | undefined;
}

export interface InspectOptions {
  /** Total caller-side inspection budget. Defaults to 30 seconds. */
  timeoutMs?: number;
  /** Cancels only the local read. The durable run is not changed. */
  signal?: AbortSignal;
}

/**
 * A handle to a durable promise. Call .result() to await its settled value.
 */
export class Handle<T> {
  readonly id: string;
  private readonly promises: PromiseNamespace;
  private readonly codec: Codec;
  private readonly network: Network;

  constructor(id: string, promises: PromiseNamespace, codec: Codec, network: Network) {
    this.id = id;
    this.promises = promises;
    this.codec = codec;
    this.network = network;
  }

  /**
   * Reads a point-in-time explanation of this run. The request is read-only
   * at the SDK layer; normal engine request processing can still expire
   * promises or deliver already-committed work.
   */
  async inspect(options: InspectOptions = {}): Promise<RunInspection> {
    const timeoutMs = normalizeWaitMs(options.timeoutMs, INSPECT_WAIT_MS, "Handle.inspect()");
    if (options.signal?.aborted) throw abortError("Handle.inspect()");

    const resources = waitState(this.promises);
    let timer: ReturnType<typeof setTimeout> | undefined;
    let removeAbortListener: (() => void) | undefined;
    const deadline = new Promise<never>((_, reject) => {
      timer = setTimeout(() => {
        reject(new Error(`Handle.inspect(): timed out after ${timeoutMs} ms`));
      }, timeoutMs);
      resources.inspectTimers++;
    });
    const cancelled = new Promise<never>((_, reject) => {
      const signal = options.signal;
      if (!signal) return;
      const onAbort = (): void => reject(abortError("Handle.inspect()"));
      signal.addEventListener("abort", onAbort, { once: true });
      removeAbortListener = () => signal.removeEventListener("abort", onAbort);
    });
    const env: RequestEnvelope<{ id: string }> = {
      kind: "run.inspect",
      head: { corrId: "", version: "" },
      data: { id: this.id },
    };

    const genericProtectedSummary = (): string =>
      JSON.stringify({ redacted: true, reason: "protected" });
    const readInspection = async (): Promise<RunInspection> => {
      const response = await this.network.send<{ id: string }, unknown>(env);
      const inspection = parseRunInspection(response.data);
      if (!isProtectedCodec(this.codec)) return inspection;

      const stored = await this.promises.get(this.id);
      if (stored.state !== inspection.root.state) {
        inspection.root.value = genericProtectedSummary();
        return inspection;
      }
      if (stored.state === "pending") {
        if (!isEmptyValue(stored.value)) {
          await decodeStoredValueAsync(this.codec, stored.value, stored.id, "value", {
            outcome: "rejected",
          });
        }
        inspection.root.value = genericProtectedSummary();
        return inspection;
      }
      if (isLifecycleSettlement(stored.state, stored.value)) {
        inspection.root.value = genericProtectedSummary();
        return inspection;
      }
      await decodeStoredValueAsync(this.codec, stored.value, stored.id, "value", {
        outcome: stored.state === "resolved" ? "resolved" : "rejected",
      });
      inspection.root.value = JSON.stringify(redactValue(stored.value, "value"));
      return inspection;
    };

    try {
      return await Promise.race([readInspection(), deadline, cancelled]);
    } finally {
      clearTimeout(timer);
      if (timer !== undefined) resources.inspectTimers--;
      removeAbortListener?.();
    }
  }

  /**
   * Waits for the promise to settle and returns the decoded value.
   * Rejects if the promise is rejected or the result wait budget expires.
   * The wait budget is caller-local and never cancels the durable run.
   *
   * Uses a hybrid strategy: a push notification via promise.register_listener
   * races against a polling loop. Polling is authoritative because the engine
   * delivers unblock as fire-and-forget with no redelivery guarantee.
   */
  async result(options: ResultWaitOptions = {}): Promise<T> {
    const timeoutMs = normalizeWaitMs(options.timeoutMs, RESULT_WAIT_MS, "Handle.result()");
    const pollIntervalMs = options.pollIntervalMs ?? POLL_INTERVAL_MS;
    if (!Number.isInteger(pollIntervalMs) || pollIntervalMs < 1 || pollIntervalMs > 2_147_483_647) {
      throw new RangeError("Handle.result(): pollIntervalMs must be a positive 32-bit timer interval");
    }
    if (options.signal?.aborted) throw abortError("Handle.result()");

    const resources = waitState(this.promises);
    resources.activeResultWaits++;
    const retirement = new AbortController();
    const failure: ResultWaitFailure = { firstError: undefined };
    let waitTimer: ReturnType<typeof setTimeout> | undefined;
    let removeAbortListener: (() => void) | undefined;
    const waitDeadline = new Promise<never>((_, reject) => {
      waitTimer = setTimeout(() => reject(
        new ResultWaitTimeoutError(this.id, timeoutMs, failure.firstError),
      ), timeoutMs);
      resources.resultWaitTimers++;
    });
    const cancelled = new Promise<never>((_, reject) => {
      const signal = options.signal;
      if (!signal) return;
      const onAbort = (): void => {
        retirement.abort();
        reject(abortError("Handle.result()"));
      };
      signal.addEventListener("abort", onAbort, { once: true });
      removeAbortListener = () => signal.removeEventListener("abort", onAbort);
    });
    const pollingPromise = this.resultViaPolling(
      retirement.signal,
      pollIntervalMs,
      timeoutMs,
      failure,
      resources,
    );

    let unsubListener: (() => void) | undefined;
    let listenerSubscriptionCounted = false;
    const trackListenerSubscription = (unsubscribe: () => void): (() => void) => {
      if (!listenerSubscriptionCounted) {
        listenerSubscriptionCounted = true;
        resources.listenerSubscriptions++;
      }
      let active = true;
      return () => {
        if (!active) return;
        active = false;
        if (listenerSubscriptionCounted) {
          listenerSubscriptionCounted = false;
          resources.listenerSubscriptions--;
        }
        unsubscribe();
      };
    };

    // Listener leg races polling; both run concurrently. Listener errors never
    // reject: a missing or malformed push is not an error.
    const listenerPromise = new Promise<T>((resolve) => {
      const inbox = this.listenerAddress();
      const env: RequestEnvelope<{ awaited: string; address: string }> = {
        kind: "promise.register_listener",
        head: { corrId: "", version: "" },
        data: { awaited: this.id, address: inbox },
      };

      this.network.subscribe(inbox, (raw) => {
        if (retirement.signal.aborted) return;
        try {
          const td = new TextDecoder();
          const msg = JSON.parse(td.decode(raw)) as { data?: { promise?: DurablePromise } };
          const p = msg.data?.promise;
          if (!p || p.state === "pending") {
            return;
          }
          if (p.state === "resolved") {
            void this.decodeSettled(p).then(resolve).catch(() => undefined);
          }
          // Non-resolved settled states fall through; polling will reject.
        } catch {
          // Malformed unblock message; polling remains authoritative.
        }
      }).then((unsubFn) => {
        const tracked = trackListenerSubscription(unsubFn);
        if (retirement.signal.aborted) {
          tracked();
          return;
        }
        unsubListener = tracked;
        const regResp = this.network.send<{ awaited: string; address: string }, { promise: DurablePromise }>(env);
        regResp.then((resp) => {
          if (retirement.signal.aborted) return;
          // Registration response carries current state; resolve immediately if already settled.
          const p = resp.data.promise;
          if (p && p.state === "resolved") {
            void this.decodeSettled(p).then(resolve).catch(() => undefined);
          }
        }).catch((error: unknown) => {
          failure.firstError ??= error;
        });
      }).catch((error: unknown) => {
        failure.firstError ??= error;
      });
    });

    try {
      return await Promise.race([pollingPromise, listenerPromise, waitDeadline, cancelled]);
    } finally {
      clearTimeout(waitTimer);
      if (waitTimer !== undefined) resources.resultWaitTimers--;
      removeAbortListener?.();
      retirement.abort();
      unsubListener?.();
      resources.activeResultWaits--;
    }
  }

  private listenerAddress(): string {
    const scope = waitState(this.promises).scope;
    const digest = createHash("sha256")
      .update(scope)
      .update("\0")
      .update(this.id)
      .digest("hex")
      .slice(0, 32);
    return `_INBOX.workflow.${digest}`;
  }

  private async decodeSettled(promise: DurablePromise): Promise<T> {
    if (isEmptyValue(promise.value) && promise.state === "resolved") {
      return undefined as T;
    }
    if (isLifecycleSettlement(promise.state, promise.value)) {
      throw new Error(`Promise "${this.id}" settled with state "${promise.state}"`);
    }
    this.codec.validateTags?.(promise.tags);
    const outcome = promise.state === "resolved" ? "resolved" : "rejected";
    const decoded = await decodeStoredValueAsync(
      this.codec,
      promise.value,
      promise.id,
      "value",
      { outcome },
    );
    if (promise.state === "resolved") return decoded as T;
    if (isProtectedCodec(this.codec)) {
      const errorKind = promise.value.headers?.[ERROR_HEADER];
      if (errorKind === "interrupted") throw new InterruptedError(promise.id);
      const payloadError = payloadTooLargeFromProtectedFailure(decoded, errorKind);
      if (payloadError !== undefined) throw payloadError;
      if (isProtectedFailure(decoded)) {
        throw new ProtectedFailureError(decoded, errorKind);
      }
      throw new Error(`Promise "${this.id}" settled with state "${promise.state}"`);
    }
    if (promise.state === "rejected" && isInterruptedValue(promise.value)) {
      throw new InterruptedError(promise.id);
    }
    if (promise.state === "rejected") {
      const payloadError = payloadTooLargeFromValue(promise.value);
      if (payloadError !== undefined) throw payloadError;
    }
    throw new Error(
      `Promise "${this.id}" settled with state "${promise.state}": ${JSON.stringify(promise.value)}`,
    );
  }

  private async resultViaPolling(
    signal: AbortSignal,
    pollIntervalMs: number,
    timeoutMs: number,
    failure: ResultWaitFailure,
    resources: WaitResourceState,
  ): Promise<T> {
    const pollAttempts = Math.max(1, Math.ceil(timeoutMs / pollIntervalMs));
    for (let i = 0; i < pollAttempts; i++) {
      signal.throwIfAborted();
      let p: DurablePromise;
      try {
        p = await this.promises.get(this.id);
      } catch (error) {
        if (signal.aborted) throw abortError("Handle.result()");
        if (!isCallerWaitTransportError(error)) throw error;
        failure.firstError ??= error;
        await waitForPoll(signal, resources, pollIntervalMs);
        continue;
      }
      signal.throwIfAborted();

      if (p.state !== "pending") {
        return this.decodeSettled(p);
      }

      await waitForPoll(signal, resources, pollIntervalMs);
    }

    signal.throwIfAborted();
    throw new ResultWaitTimeoutError(this.id, timeoutMs, failure.firstError);
  }
}

// ---- PromiseNamespace ----

export class PromiseNamespace {
  private readonly network: Network;
  private readonly codec: Codec;

  constructor(network: Network, codec: Codec) {
    this.network = network;
    this.codec = codec;
  }

  /**
   * Create a durable promise.
   * Returns a Handle that can be used to await the result.
   */
  async create(
    id: string,
    opts: { timeoutAt: number; param?: unknown; tags?: Record<string, string> },
  ): Promise<Handle<unknown>> {
    this.codec.validateTags?.(opts.tags);
    const param: Value | undefined = isProtectedCodec(this.codec)
      ? await this.codec.encodeAsync(opts.param === undefined ? null : opts.param, {
          promiseId: id,
          field: "param",
        })
      : opts.param !== undefined
        ? this.codec.encode(opts.param)
        : undefined;

    const data: PromiseCreateData = {
      id,
      timeoutAt: opts.timeoutAt,
      ...(param !== undefined ? { param } : {}),
      ...(opts.tags !== undefined ? { tags: opts.tags } : {}),
    };

    const env: RequestEnvelope<PromiseCreateData> = {
      kind: "promise.create",
      head: { corrId: "", version: "" },
      data,
    };

    try {
      await this.network.send(env);
    } catch (error) {
      const mapped = mapCancellationError(error, "promise.create", {
        parentId: opts.tags?.["workflow:parent"],
      });
      if (mapped instanceof ParentCanceledError) throw mapped;
      throw error;
    }
    return new Handle(id, this, this.codec, this.network);
  }

  /** Get a durable promise by ID. */
  async get(id: string): Promise<DurablePromise> {
    const env: RequestEnvelope<{ id: string }> = {
      kind: "promise.get",
      head: { corrId: "", version: "" },
      data: { id },
    };

    const resp = await this.network.send<{ id: string }, { promise: DurablePromise }>(env);
    return resp.data.promise;
  }

  /** @internal Counts for resource-bound tests; not part of the supported API. */
  resourceCountsForTest(): PromiseNamespaceResourceCounts {
    const state = waitStates.get(this);
    return {
      activeResultWaits: state?.activeResultWaits ?? 0,
      resultWaitTimers: state?.resultWaitTimers ?? 0,
      pollTimers: state?.pollTimers ?? 0,
      inspectTimers: state?.inspectTimers ?? 0,
      listenerSubscriptions: state?.listenerSubscriptions ?? 0,
    };
  }

  /** Resolve a durable promise with a value. */
  async resolve(id: string, value?: unknown): Promise<DurablePromise> {
    const encodedValue: Value = isProtectedCodec(this.codec)
      ? await this.codec.encodeAsync(value === undefined ? null : value, {
          promiseId: id,
          field: "value",
          outcome: "resolved",
        })
      : value !== undefined
        ? this.codec.encode(value)
        : {};

    const data: PromiseSettleData = {
      id,
      state: "resolved",
      value: encodedValue,
    };

    const env: RequestEnvelope<PromiseSettleData> = {
      kind: "promise.settle",
      head: { corrId: "", version: "" },
      data,
    };

    let resp;
    try {
      resp = await this.network.send<
        PromiseSettleData,
        { promise: DurablePromise }
      >(env);
    } catch (error) {
      throw mapCompensationError(error, "promise.settle") ?? error;
    }
    return resp.data.promise;
  }

  /** Reject a durable promise with an error value. */
  async reject(id: string, reason?: unknown): Promise<DurablePromise> {
    const encodedValue: Value = await encodeFailureWithCodec(
      this.codec,
      reason,
      { promiseId: id, field: "value", errorKind: "application" },
      () => reason !== undefined ? this.codec.encode(reason) : {},
    );

    const data: PromiseSettleData = {
      id,
      state: "rejected",
      value: encodedValue,
    };

    const env: RequestEnvelope<PromiseSettleData> = {
      kind: "promise.settle",
      head: { corrId: "", version: "" },
      data,
    };

    let resp;
    try {
      resp = await this.network.send<
        PromiseSettleData,
        { promise: DurablePromise }
      >(env);
    } catch (error) {
      throw mapCompensationError(error, "promise.settle") ?? error;
    }
    return resp.data.promise;
  }
}

// ---- WorkflowNamespace ----

export class WorkflowNamespace {
  constructor(private readonly client: Client) {}

  /**
   * Start a durable workflow instance identified by `id`.
   * Delegates to client.run(); idempotent on repeat calls with the same id.
   */
  async start<T = unknown>(
    id: string,
    fnName: string,
    args?: unknown[],
    opts?: WorkflowStartOptions,
  ): Promise<Handle<T>>;
  async start<Input, Output>(
    id: string,
    definition: WorkflowDefinition<Input, Output>,
    input: Input,
    opts?: WorkflowStartOptions,
  ): Promise<Handle<Output>>;
  async start(
    id: string,
    fnNameOrDefinition: unknown,
    argsOrInput?: unknown,
    opts: WorkflowStartOptions = {},
  ): Promise<Handle<unknown>> {
    if (typeof fnNameOrDefinition === "string") {
      const args = argsOrInput === undefined ? [] : argsOrInput as unknown[];
      return this.client.run(id, fnNameOrDefinition, args, { version: opts.version });
    }
    if (!isWorkflowDefinition(fnNameOrDefinition)) {
      throw new TypeError("workflows.start() requires a function name or workflow definition");
    }
    return this.client.run(id, fnNameOrDefinition.name, [argsOrInput], {
      version: opts.version ?? fnNameOrDefinition.version,
    });
  }

  /**
   * Fetch the current state of a workflow by id.
   */
  async get(id: string): Promise<DurablePromise> {
    return this.client.promises.get(id);
  }

  /** Record one durable cancellation intent for a workflow run. */
  async cancel(id: string, options: CancelRunOptions): Promise<CancelRunResult>;
  async cancel(
    id: string,
    code: string,
    detail?: string,
    requester?: string,
    cancelId?: string,
  ): Promise<CancelRunResult>;
  async cancel(
    id: string,
    optionsOrCode: CancelRunOptions | string,
    detail?: string,
    requester?: string,
    cancelId?: string,
  ): Promise<CancelRunResult> {
    return typeof optionsOrCode === "string"
      ? this.client.cancellations.cancel(
          id,
          optionsOrCode,
          detail,
          requester,
          cancelId,
        )
      : this.client.cancellations.cancel(id, optionsOrCode);
  }

  /** Read the retained cancellation record and root promise. */
  async getCancellation(id: string): Promise<CancellationReadResult> {
    return this.client.cancellations.get(id);
  }

  /** Read the durable compensation record and root promise. */
  async getCompensation(id: string): Promise<CompensationReadResult> {
    return this.client.compensations.get(id);
  }

  /** Resolve an open compensation intervention as the operator. */
  async resolveCompensation(
    id: string,
    options: ResolveCompensationOptions,
  ): Promise<CompensationResolutionResult> {
    return this.client.compensations.resolve(id, options);
  }

  /** Record the caller's external-effect reconciliation. */
  async reconcileCancellation(
    id: string,
    options: ReconcileCancellationOptions,
  ): Promise<CancellationReadResult>;
  async reconcileCancellation(
    id: string,
    outcome: ReconcileOutcome,
    evidence?: string,
  ): Promise<CancellationReadResult>;
  async reconcileCancellation(
    id: string,
    optionsOrOutcome: ReconcileCancellationOptions | ReconcileOutcome,
    evidence?: string,
  ): Promise<CancellationReadResult> {
    return typeof optionsOrOutcome === "string"
      ? this.client.cancellations.reconcile(id, optionsOrOutcome, evidence)
      : this.client.cancellations.reconcile(id, optionsOrOutcome);
  }
}

// ---- Client ----

export class Client {
  readonly promises: PromiseNamespace;
  readonly cancellations: CancellationNamespace;
  readonly compensations: CompensationNamespace;
  readonly schedules: ScheduleNamespace;
  readonly workflows: WorkflowNamespace;
  readonly waits: WaitNamespace;
  readonly signals: SignalNamespace;
  readonly group: string;
  readonly pid: string;
  readonly origin: string;

  private readonly network: Network;
  private readonly codec: Codec;
  private readonly registry: FunctionRegistry;
  private readonly trace: TraceCollector;
  private readonly payloadProtection: PayloadProtection | undefined;
  private readonly activeLocalRuns = new Set<string>();

  private constructor(
    network: Network,
    codec: Codec,
    group: string,
    pid: string,
    trace: TraceCollector,
    origin: string,
    payloadProtection?: PayloadProtection,
    private readonly scopedRoot?: string,
  ) {
    if (payloadProtection !== undefined) {
      assertTransportOrigin(network, origin);
    }
    this.network = network;
    this.codec = codec;
    this.group = group;
    this.pid = pid;
    this.origin = origin;
    this.trace = trace;
    this.payloadProtection = payloadProtection;
    this.promises = new PromiseNamespace(network, codec);
    this.cancellations = new CancellationNamespace(network, codec);
    this.compensations = new CompensationNamespace(network, codec);
    this.schedules = new ScheduleNamespace(network, codec);
    this.workflows = new WorkflowNamespace(this);
    this.waits = new WaitNamespace(this.promises);
    this.signals = new SignalNamespace(network, codec);
    this.registry = new FunctionRegistry();
  }

  /**
   * Connect to the durable-nats server and return a ready Client.
   * Requests travel over HTTP (Connect-RPC); work delivery and subscriptions use NATS.
   */
  static async connect(opts: ConnectOptions): Promise<Client> {
    const protection = protectionFor(opts.payloadProtection);
    const pid =
      opts.pid ??
      (() => {
        const bytes = new Uint8Array(8);
        crypto.getRandomValues(bytes);
        return Array.from(bytes)
          .map((b) => b.toString(16).padStart(2, "0"))
          .join("");
      })();

    const origin = opts.origin ?? opts.group;
    const codec = codecFor(origin, opts.codec ?? defaultCodec, protection);
    const trace = opts.trace ?? noOpTrace;

    const network: Network = new ConnectNetwork(
      opts.natsUrl,
      opts.httpUrl,
      origin,
      opts.requestTimeoutMs,
      opts.httpBodyLimitBytes,
    );
    try {
      assertTransportOrigin(network, origin);
    } catch (error) {
      await network.close().catch(() => undefined);
      throw error;
    }
    return new Client(network, codec, opts.group, pid, trace, origin, protection);
  }

  /**
   * Create an in-process Client instance backed by LocalNetwork.
   * No Docker or NATS required. Suitable for unit tests.
   */
  static local(opts: LocalOptions = {}): Client {
    const group = opts.group ?? "local";
    const protection = protectionFor(opts.payloadProtection);
    const codec = codecFor(group, opts.codec ?? defaultCodec, protection);
    const trace = opts.trace ?? noOpTrace;
    const network = new LocalNetwork(
      opts.payloadLimitBytes !== undefined
        ? { payloadLimitBytes: opts.payloadLimitBytes }
        : {},
    );
    const pid = randomHex(8);
    return new Client(network, codec, group, pid, trace, group, protection);
  }

  /** Encode an application key as a stable, dot-free workflow root ID. */
  static workflowId(key: string): string {
    if (typeof key !== "string" || !key) throw new TypeError("Expected a nonempty application key");
    return `id1-${createHash("sha256").update(JSON.stringify(key)).digest("base64url")}`;
  }

  /** Borrow this connection for one root and its descendants. Close the original client. */
  forWorkflow(rootId: string): Client {
    if (this.codec.protected || this.payloadProtection) {
      throw new TypeError("Workflow origins do not support protected codecs");
    }
    if (!(this.network instanceof ConnectNetwork)) {
      throw new TypeError("Workflow origins require an unscoped connected client");
    }
    const origin = workflowOrigin(this.origin, rootId);
    return new Client(
      forOrigin(this.network, origin, this.origin), this.codec, this.group, this.pid,
      this.trace, origin, undefined, rootId,
    );
  }

  actor(name: string, key: string): ActorClient {
    return new ActorClient(
      this.network,
      name,
      key,
      this.codec,
      `nats://${deliverySubject(this.group, this.network)}`,
      this.scopedRoot,
    );
  }

  actorWorker<S>(name: string, initialState: S, options?: ActorWorkerOptions): ActorWorker<S> {
    return new ActorWorker(this.network, name, initialState, {
      ...options,
      workflowTarget: options?.workflowTarget ?? `nats://${deliverySubject(this.group, this.network)}`,
      ...(this.scopedRoot === undefined ? {} : { workflowRoot: this.scopedRoot }),
    }, this.codec);
  }

  object<S, H extends ObjectHandlers<S>, V extends ObjectViews<S>, E extends ExclusiveObjectHandlers<S>>(
    definition: ObjectDefinition<S, H, V, E>,
    key: string,
  ): ObjectHandle<S, H, V, E> {
    return new ObjectHandle(this.network, definition, key, this.codec);
  }

  /**
   * Record one durable cancellation intent for a run. The returned record
   * retains the first intent for the run; `created` is false on a retry.
   */
  async cancel(id: string, options: CancelRunOptions): Promise<CancelRunResult>;
  async cancel(
    id: string,
    code: string,
    detail?: string,
    requester?: string,
    cancelId?: string,
  ): Promise<CancelRunResult>;
  async cancel(
    id: string,
    optionsOrCode: CancelRunOptions | string,
    detail?: string,
    requester?: string,
    cancelId?: string,
  ): Promise<CancelRunResult> {
    return typeof optionsOrCode === "string"
      ? this.cancellations.cancel(
          id,
          optionsOrCode,
          detail,
          requester,
          cancelId,
        )
      : this.cancellations.cancel(id, optionsOrCode);
  }

  /** Read the retained cancellation record and root promise for a run. */
  async getCancellation(id: string): Promise<CancellationReadResult> {
    return this.cancellations.get(id);
  }

  /** Record the caller's external-effect reconciliation for a run. */
  async reconcileCancellation(
    id: string,
    options: ReconcileCancellationOptions,
  ): Promise<CancellationReadResult>;
  async reconcileCancellation(
    id: string,
    outcome: ReconcileOutcome,
    evidence?: string,
  ): Promise<CancellationReadResult>;
  async reconcileCancellation(
    id: string,
    optionsOrOutcome: ReconcileCancellationOptions | ReconcileOutcome,
    evidence?: string,
  ): Promise<CancellationReadResult> {
    return typeof optionsOrOutcome === "string"
      ? this.cancellations.reconcile(id, optionsOrOutcome, evidence)
      : this.cancellations.reconcile(id, optionsOrOutcome);
  }

  /** Declare a compensation plan for an acquired run. */
  async beginCompensation(
    id: string,
    options: BeginCompensationOptions,
  ): Promise<CompensationBeginResult> {
    return this.compensations.begin(id, options);
  }

  /** Report a compensation action start, outcome, or wait. */
  async reportCompensationAction(
    id: string,
    options: ReportCompensationActionOptions,
  ): Promise<CompensationReadResult> {
    return this.compensations.reportAction(id, options);
  }

  /** Open a structured intervention for a compensation action. */
  async openCompensationIntervention(
    id: string,
    options: OpenCompensationInterventionOptions,
  ): Promise<CompensationReadResult> {
    return this.compensations.openIntervention(id, options);
  }

  /** Read the durable compensation record and root promise. */
  async getCompensation(id: string): Promise<CompensationReadResult> {
    return this.compensations.get(id);
  }

  /** Resolve an open compensation intervention as the operator. */
  async resolveCompensation(
    id: string,
    options: ResolveCompensationOptions,
  ): Promise<CompensationResolutionResult> {
    return this.compensations.resolve(id, options);
  }

  /**
   * Register a named function handler.
   *
   * @param name  - Function name used to route execute messages.
   * @param fn    - Handler function (plain async OR generator function*).
   * @param opts  - Options including retry policy.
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
  register(
    name: string,
    fn: (ctx: Context, ...args: unknown[]) => unknown,
    opts?: RegisterOptions,
  ): void;
  register(
    nameOrDefinition: unknown,
    handlerOrOpts?: unknown,
    maybeOpts: RegisterOptions = {},
  ): void {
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
      throw new TypeError("client.register() requires a function name or workflow definition");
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
   * Run a registered function as a durable execution and return a Handle.
   *
   * The function is dispatched by creating a promise+task with the
   * `workflow:fn` tag set to `name`.
   *
   * @deprecated Use client.workflows.start(id, fnName, args) instead.
   */
  async run<T = unknown>(
    id: string,
    name: string,
    args: unknown[] = [],
    opts: RunOptions = {},
  ): Promise<Handle<T>> {
    if (this.scopedRoot !== undefined && id !== this.scopedRoot) {
      throw new TypeError("Workflow start ID must match the scoped root ID");
    }
    if (opts.version !== undefined) validateFunctionVersion(opts.version);
    const version = opts.version;
    const registered = this.registry.get(name, version);
    if (!registered && this.network instanceof LocalNetwork) {
      throw new Error(`Client.run(): no handler registered for "${name}"`);
    }

    const timeoutAt =
      opts.timeoutAt ?? (this.network.now?.() ?? Date.now()) + 24 * 60 * 60 * 1000;
    const encodedArgs = await encodeWithCodec(this.codec, args, {
      promiseId: id,
      field: "param",
    });
    const argsTag = isProtectedCodec(this.codec)
      ? { "workflow:args": this.codec.fingerprint(args) }
      : {};
    const protectedTags = (tags: Record<string, string>): Record<string, string> => {
      const merged = { ...tags, ...argsTag };
      this.codec.validateTags?.(merged);
      return merged;
    };

    if (this.network instanceof LocalNetwork) {
      // Local backend: create the promise directly and dispatch inline.
      // Use "workers.<group>" as target (LocalNetwork resolves plain subjects).
      const data: PromiseCreateData = {
        id,
        timeoutAt,
        param: encodedArgs,
        tags: protectedTags({
          "workflow:invoke": name,
          "workflow:fn": name,
          ...(version !== undefined ? { "workflow:fn-version": version } : {}),
          "workflow:target": workerSubject(this.group),
          "workflow:branch": id,
          "workflow:origin": this.origin,
        }),
      };
      const createEnv: RequestEnvelope<PromiseCreateData> = {
        kind: "promise.create",
        head: { corrId: "", version: "" },
        data,
      };
      const { data: { promise } } = await this.network.send<PromiseCreateData, { promise: DurablePromise }>(createEnv);
      const requiredVersion = promise.tags["workflow:fn-version"];
      const serves = requiredVersion === undefined ||
        (promise.tags["workflow:fn"] === name && requiredVersion === version);
      if (promise.state === "pending" && serves && !this.activeLocalRuns.has(promise.id)) {
        this.activeLocalRuns.add(promise.id);
        void (async () => {
          try {
            await this.runLocal(promise, name, args, registered);
          } catch (error) {
            if (!isProtectionError(error)) throw error;
            console.error(
              `[client] ${error.message} for ${promise.id}; leaving the local run pending`,
            );
          } finally {
            this.activeLocalRuns.delete(promise.id);
          }
        })();
      }
    } else {
      // NATS backend: promise.create with workflow:target = "nats://workers.<group>"
      // triggers the server to publish an execute message to the worker subject.
      // The server requires workflow:target to be a full nats:// URL.
      const data: PromiseCreateData = {
        id,
        timeoutAt,
        param: encodedArgs,
        tags: protectedTags({
          "workflow:fn": name,
          ...(version !== undefined ? { "workflow:fn-version": version } : {}),
          "workflow:target": `nats://${deliverySubject(this.group, this.network)}`,
          "workflow:branch": id,
          "workflow:origin": this.origin,
        }),
      };
      const createEnv: RequestEnvelope<PromiseCreateData> = {
        kind: "promise.create",
        head: { corrId: "", version: "" },
        data,
      };
      await this.network.send(createEnv);
    }

    return new Handle<T>(id, this.promises, this.codec, this.network);
  }

  /** Execute a function in-process (LocalNetwork only). */
  private async runLocal(
    promise: DurablePromise,
    name: string,
    args: unknown[],
    registered: RegisteredFn | undefined,
  ): Promise<void> {
    const fn = registered?.fn;
    const retry = registered?.retry;
    if (!fn) return;

    const promiseId = promise.id;
    const { Context } = await import("./context.js");
    const { runCoroutineWithRegistration } = await import("./coroutine.js");
    const contextFor = (retryAttempt: number): Context => new Context({
      corrId: promiseId,
      attempt: retryAttempt,
      retryAttempt,
      network: this.network,
      codec: this.codec,
      pid: this.pid,
      ttl: 30_000,
      group: this.group,
      registry: this.registry,
      parentTimeout: promise.timeoutAt,
    });

    let value: unknown;
    let state: "resolved" | "rejected" = "resolved";
    let decodeRejection: Value | undefined;
    let validationRejection: Value | undefined;
    let inputArgs = args;

    try {
      inputArgs = validateWorkflowInput(name, registered?.validate, args);
    } catch (error) {
      if (!(error instanceof WorkflowInputValidationError)) throw error;
      state = "rejected";
      validationRejection = await encodeFailureWithCodec(
        this.codec,
        error,
        { promiseId, field: "value", errorKind: "invalid_input" },
        () => invalidInputFailureValue(error),
      );
      this.trace.run(promiseId);
      this.trace.reject(promiseId, error);
    }

    if (validationRejection !== undefined) {
      await this.settleLocal(promiseId, "rejected", validationRejection);
      return;
    }

    if (isGeneratorFunction(fn)) {
      // Retry loop for generator functions, mirroring the plain-async branch
      // below. Each attempt re-invokes the generator from scratch (the engine
      // replays settled child promises automatically via EffectsCache).
      const retryPolicy = retry ?? new Never();
      let retryAttempt = 0;
      let settledByCompensation = false;
      while (true) {
        const delay = retryPolicy.nextDelayMs(retryAttempt);
        if (delay === null) {
          state = "rejected";
          value = { message: `Function "${name}" exhausted retry attempts` };
          this.trace.reject(promiseId, value);
          break;
        }
        if (delay > 0) {
          await new Promise<void>((r) => setTimeout(r, delay));
        }
        const ctx = contextFor(retryAttempt);
        const gen = (fn as (ctx: unknown, ...args: unknown[]) => Generator<unknown, unknown, unknown>)(ctx, ...inputArgs);
        let result: Awaited<ReturnType<typeof runCoroutineWithRegistration>>;
        try {
          // eslint-disable-next-line @typescript-eslint/no-explicit-any -- dynamic import
          result = await runCoroutineWithRegistration(promiseId, gen as any, {
            network: this.network,
            codec: this.codec,
            pid: this.pid,
            ttl: 30_000,
            group: this.group,
            registry: this.registry,
            preload: [],
            trace: this.trace,
          }, registered);
        } catch (err) {
          if (err instanceof ValueDecodeError) {
            state = "rejected";
            decodeRejection = decodeFailureValue(err);
            this.trace.reject(promiseId, err);
            break;
          }
          if (err instanceof TransientError) {
            console.error(`[client] ${err.message} for ${promiseId}`, err.cause);
            return;
          }
          if (err instanceof NondeterminismError) {
            console.error(`[client] ${err.message} in ${promiseId}`);
            return;
          }
          throw err;
        }

        if (result.type === "done") {
          value = result.value;
          settledByCompensation = result.settledByCompensation === true;
          break;
        }
        if (result.type === "suspended") {
          // Suspended (likely rpc); LocalNetwork doesn't drive remote workers,
          // so leave the promise pending and return.
          return;
        }
        if (result.settledByCompensation === true) {
          settledByCompensation = true;
          state = "rejected";
          value = clientFailureInput(this.codec, result.error);
          break;
        }
        // error; try next attempt.
        retryAttempt++;
        const nextDelay = retryPolicy.nextDelayMs(retryAttempt);
        if (nextDelay === null) {
          state = "rejected";
          value = clientFailureInput(this.codec, result.error);
          this.trace.reject(promiseId, result.error);
          break;
        }
      }
      if (settledByCompensation) return;
    } else {
      this.trace.run(promiseId);
      const retryPolicy = retry ?? new Never();
      let retryAttempt = 0;
      while (true) {
        const delay = retryPolicy.nextDelayMs(retryAttempt);
        if (delay === null) {
          state = "rejected";
          value = { message: `Function "${name}" exhausted retry attempts` };
          this.trace.reject(promiseId, value);
          break;
        }
        if (delay > 0) {
          await new Promise<void>((r) => setTimeout(r, delay));
        }
        const ctx = contextFor(retryAttempt);
        try {
          value = await Promise.resolve(fn(ctx, ...inputArgs));
          this.trace.return(promiseId, value);
          break;
        } catch (err) {
          retryAttempt++;
          const nextDelay = retryPolicy.nextDelayMs(retryAttempt);
          if (nextDelay === null) {
            state = "rejected";
            value = clientFailureInput(this.codec, err);
            this.trace.reject(promiseId, err);
            break;
          }
        }
      }
    }

    const encodedResult = decodeRejection ?? (state === "resolved"
      ? await encodeWithCodec(this.codec, value, {
          promiseId,
          field: "value",
          outcome: "resolved",
        })
      : await encodeFailureWithCodec(
          this.codec,
          value,
          { promiseId, field: "value", errorKind: "application" },
          () => this.codec.encode(value),
        ));
    await this.settleLocal(promiseId, state, encodedResult);
  }

  private async settleLocal(
    promiseId: string,
    state: "resolved" | "rejected",
    value: Value,
  ): Promise<void> {
    const settleData: PromiseSettleData = { id: promiseId, state, value };
    const settleEnv: RequestEnvelope<PromiseSettleData> = {
      kind: "promise.settle",
      head: { corrId: "", version: "" },
      data: settleData,
    };
    try {
      await this.network.send(settleEnv);
    } catch (error) {
      if (!(error instanceof PayloadTooLargeError)) return;
      const failureValue = await encodeFailureWithCodec(
        this.codec,
        error,
        { promiseId, field: "value", errorKind: "payload_too_large" },
        () => payloadTooLargeFailureValue(error),
      );
      const failure: PromiseSettleData = {
        id: promiseId,
        state: "rejected",
        value: failureValue,
      };
      await this.network.send({
        kind: "promise.settle",
        head: { corrId: "", version: "" },
        data: failure,
      }).catch(() => undefined);
    }
  }

  /** Close the underlying network connection. */
  async close(): Promise<void> {
    await this.network.close();
  }

  /** @internal Counts for resource-bound tests; not part of the supported API. */
  resourceCountsForTest(): ClientResourceCounts {
    const network =
      this.network instanceof LocalNetwork || this.network instanceof ConnectNetwork
        ? this.network.resourceCountsForTest()
        : undefined;
    return {
      activeLocalRuns: this.activeLocalRuns.size,
      waits: this.promises.resourceCountsForTest(),
      network,
    };
  }

  /**
   * Return the discovery metadata reported by the engine instance that
   * answers. The default transport is Connect; pass `transport: "nats"` to
   * use the NATS request path.
   */
  async engineInfo(options: EngineDiscoveryOptions = {}): Promise<EngineInfo> {
    return discoverEngine(this.network, options);
  }
}

function isCallerWaitTransportError(error: unknown): boolean {
  if (isUnrecognizedReply(error)) return false;
  if (isInfrastructureError(error)) return true;
  const status = statusOf(error);
  return status === 401 || status === 403 || status === 408 || status === 429;
}

function waitForPoll(signal: AbortSignal, resources: WaitResourceState, pollIntervalMs: number): Promise<void> {
  return new Promise<void>((resolve) => {
    const timer = setTimeout(finish, pollIntervalMs);
    resources.pollTimers++;
    signal.addEventListener("abort", finish, { once: true });
    if (signal.aborted) finish();

    function finish(): void {
      clearTimeout(timer);
      resources.pollTimers--;
      signal.removeEventListener("abort", finish);
      resolve();
    }
  });
}

function normalizeWaitMs(value: number | undefined, fallback: number, operation: string): number {
  if (value === undefined) return fallback;
  if (!Number.isFinite(value) || value < 0) {
    throw new RangeError(`${operation}: timeoutMs must be a finite non-negative number`);
  }
  return Math.floor(value);
}

function abortError(operation: string): Error {
  const error = new Error(`${operation}: cancelled by caller`);
  error.name = "AbortError";
  return error;
}

// ---- Utilities ----

function randomHex(bytes: number): string {
  const arr = new Uint8Array(bytes);
  crypto.getRandomValues(arr);
  return Array.from(arr)
    .map((b) => b.toString(16).padStart(2, "0"))
    .join("");
}

function isGeneratorFunction(fn: unknown): boolean {
  if (typeof fn !== "function") return false;
  const ctor = fn.constructor;
  if (!ctor) return false;
  const name = (ctor as { name?: string }).name ?? "";
  return name === "GeneratorFunction" || name === "AsyncGeneratorFunction";
}
