/**
 * Durable run cancellation: wire records, client operations, and the shared
 * worker observation state.
 *
 * The engine owns the cancellation decision. The SDK records one intent per
 * call, reads the retained outcome, and lets a worker observe a winning
 * cancellation from its heartbeat before it acknowledges cleanup.
 */

import { randomBytes } from "node:crypto";
import type { Network } from "./network.js";
import {
  AckConflictError,
  CancelIdConflictError,
  CancellationError,
  CleanupHookAlreadyRegisteredError,
  ReconcileConflictError,
  UnsupportedEnvelope,
  isInfrastructureError,
  mapCancellationError,
} from "./errors.js";
import type {
  DurablePromise,
  RequestEnvelope,
  ResponseEnvelope,
} from "./wire.js";

export const CANCEL_REASON_VERSION = 1;
export const CANCEL_SEND_ATTEMPTS = 3;

export type CancelCertainty = "none" | "completed" | "unknown";
export type CleanupOutcome = "completed" | "failed" | "skipped" | "timed_out";
export type ReconcileOutcome = "no_effect" | "effect_kept" | "effect_reverted";
export type CancellationStage =
  | "accepted"
  | "worker_observed"
  | "acknowledged"
  | "reconciled";
export type CancellationWinner = "canceled" | "completed_before_cancel";

export interface CancelReason {
  version: number;
  code: string;
  detail: string;
  requester?: string;
  requesterAuthenticated: boolean;
  requestedAt: number;
}

export interface CancelLease {
  pid: string;
  version: number;
}

export interface CancelEffect {
  certainty: CancelCertainty;
  evidence?: string;
}

export interface CancelCleanup {
  outcome: CleanupOutcome;
}

export interface CancelWorkerAck {
  pid: string;
  version: number;
  effect: CancelEffect;
  cleanup: CancelCleanup;
  acknowledgedAt: number;
}

export interface CancelChildSummary {
  id: string;
  state: string;
  canceled: boolean;
  cancelId?: string;
  stage?: string;
}

export interface CancelDetachedSummary {
  id: string;
  state: string;
}

export interface CancelReconciliation {
  outcome: ReconcileOutcome;
  evidence: string;
  reconciledAt: number;
}

export interface CancellationRecord {
  id: string;
  cancelId: string;
  rootId: string;
  rootCancelId: string;
  stage: CancellationStage;
  winner: CancellationWinner;
  reason: CancelReason;
  lease?: CancelLease;
  worker?: CancelWorkerAck;
  effect: CancelEffect;
  children: CancelChildSummary[];
  detached: CancelDetachedSummary[];
  childrenTruncated: boolean;
  detachedTruncated: boolean;
  acceptedAt: number;
  workerObservedAt?: number;
  acknowledgedAt?: number;
  reconciledAt?: number;
  reconciliation?: CancelReconciliation;
  rootState: DurablePromise["state"];
  settledAt?: number;
  intentDigest: string;
  ackDigest?: string;
  reconcileDigest?: string;
}

export interface CancellationNotice {
  id: string;
  cancelId: string;
  stage: CancellationStage;
  reason: CancelReason;
  lease?: CancelLease;
  effect: CancelEffect;
  acceptedAt: number;
  workerObservedAt?: number;
}

export interface CancellationReadResult {
  readonly cancellation: CancellationRecord;
  readonly promise: DurablePromise;
  /** Alias for cancellation, for callers that prefer the shorter name. */
  readonly record: CancellationRecord;
}

export interface CancelRunResult extends CancellationReadResult {
  readonly created: boolean;
}

export interface CancelRunOptions {
  /** Required application reason code, 1 to 64 UTF-8 bytes. */
  code: string;
  /** Optional human-readable detail, at most 1024 UTF-8 bytes. */
  detail?: string;
  /** Optional caller identity, at most 256 UTF-8 bytes. */
  requester?: string;
  /** Stable cancel operation identity. Generated once per call when omitted. */
  cancelId?: string;
}

export interface ReconcileCancellationOptions {
  outcome: ReconcileOutcome;
  /** Optional external-effect evidence, at most 2048 UTF-8 bytes. */
  evidence?: string;
}

export interface CleanupHookEffect {
  certainty: CancelCertainty;
  evidence?: string;
}

/**
 * Cleanup runs in the worker after it observes a winning cancellation. The
 * returned evidence is reported to the engine as the best known effect.
 */
export type CleanupHook = () =>
  | void
  | CleanupHookEffect
  | Promise<void | CleanupHookEffect>;

/** A cancellation observation delivered to a running handler's context. */
export interface ContextCancellation {
  readonly runId: string;
  readonly cancelled: boolean;
  readonly signal: AbortSignal;
  readonly notice: CancellationNotice | undefined;
  readonly record: CancellationRecord | undefined;
  readonly parentId: string | undefined;
  registerCleanup(hook: CleanupHook): void;
}

export interface CancellationObservation {
  readonly record?: CancellationRecord;
  readonly notice?: CancellationNotice;
  readonly lease?: CancelLease;
  readonly parentCanceled?: boolean;
  readonly parentId?: string;
}

export interface RunCancellationListener {
  onObserved(run: RunCancellation): void;
  onCleanupHookRegistered(run: RunCancellation): void;
}

/**
 * Per-delivery cancellation state shared by the worker, context, and
 * coroutine. One instance covers one (run id, lease version) delivery.
 */
export class RunCancellation implements ContextCancellation {
  readonly runId: string;
  private readonly controller = new AbortController();
  private readonly listener: RunCancellationListener;
  private observedFlag = false;
  private noticeValue: CancellationNotice | undefined;
  private recordValue: CancellationRecord | undefined;
  private leaseValue: CancelLease | undefined;
  private parentIdValue: string | undefined;
  private cleanupHookValue: CleanupHook | undefined;
  private cleanupStarted = false;
  private noHookHandled = false;
  private ackStarted = false;
  private lateDiscoveryStarted = false;

  constructor(runId: string, listener: RunCancellationListener) {
    this.runId = runId;
    this.listener = listener;
  }

  get cancelled(): boolean {
    return this.observedFlag;
  }

  get signal(): AbortSignal {
    return this.controller.signal;
  }

  get notice(): CancellationNotice | undefined {
    return this.noticeValue;
  }

  get record(): CancellationRecord | undefined {
    return this.recordValue;
  }

  get lease(): CancelLease | undefined {
    return this.leaseValue;
  }

  get parentId(): string | undefined {
    return this.parentIdValue;
  }

  get cleanupHook(): CleanupHook | undefined {
    return this.cleanupHookValue;
  }

  /** Returns true only for the first observation of this delivery. */
  observe(observation: CancellationObservation): boolean {
    if (observation.record !== undefined) this.recordValue = observation.record;
    if (observation.notice !== undefined) this.noticeValue = observation.notice;
    if (observation.lease !== undefined) this.leaseValue = observation.lease;
    if (observation.parentId !== undefined) {
      this.parentIdValue = observation.parentId;
    }
    if (this.observedFlag) return false;
    this.observedFlag = true;
    this.controller.abort();
    this.listener.onObserved(this);
    return true;
  }

  setRecord(record: CancellationRecord): void {
    this.recordValue = record;
    if (record.lease !== undefined) this.leaseValue = record.lease;
  }

  registerCleanup(hook: CleanupHook): void {
    if (typeof hook !== "function") {
      throw new TypeError("cleanup hook must be a function");
    }
    if (this.cleanupHookValue !== undefined) {
      throw new CleanupHookAlreadyRegisteredError(this.runId);
    }
    this.cleanupHookValue = hook;
    if (this.observedFlag) this.listener.onCleanupHookRegistered(this);
  }

  /** Claims the hook run; false when a hook already ran. */
  beginCleanup(): boolean {
    if (this.cleanupStarted) return false;
    this.cleanupStarted = true;
    return true;
  }

  /** Claims the no-hook acknowledgement path. */
  beginNoHookCleanup(): boolean {
    if (this.noHookHandled) return false;
    this.noHookHandled = true;
    return true;
  }

  /** Claims the single acknowledgement for this delivery. */
  beginAck(): boolean {
    if (this.ackStarted) return false;
    this.ackStarted = true;
    return true;
  }

  /** Claims the single late-discovery read for this delivery. */
  beginLateDiscovery(): boolean {
    if (this.lateDiscoveryStarted) return false;
    this.lateDiscoveryStarted = true;
    return true;
  }
}

// ---- Wire decoding ----

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function toNumber(value: unknown, fallback = 0): number {
  if (typeof value === "number" && Number.isFinite(value)) return value;
  if (typeof value === "string" && value !== "") {
    const parsed = Number(value);
    if (Number.isFinite(parsed)) return parsed;
  }
  return fallback;
}

function optionalNumber(value: unknown): number | undefined {
  if (value === undefined || value === null) return undefined;
  return toNumber(value);
}

function optionalString(value: unknown): string | undefined {
  return typeof value === "string" ? value : undefined;
}

function parseReason(value: unknown): CancelReason {
  const raw = isRecord(value) ? value : {};
  const requester = optionalString(raw["requester"]);
  return {
    version: toNumber(raw["version"], CANCEL_REASON_VERSION),
    code: typeof raw["code"] === "string" ? raw["code"] : "",
    detail: typeof raw["detail"] === "string" ? raw["detail"] : "",
    ...(requester !== undefined ? { requester } : {}),
    requesterAuthenticated: raw["requesterAuthenticated"] === true,
    requestedAt: toNumber(raw["requestedAt"]),
  };
}

function parseLease(value: unknown): CancelLease | undefined {
  if (!isRecord(value)) return undefined;
  return {
    pid: typeof value["pid"] === "string" ? value["pid"] : "",
    version: toNumber(value["version"]),
  };
}

function parseEffect(value: unknown): CancelEffect {
  const raw = isRecord(value) ? value : {};
  const certainty = raw["certainty"];
  const evidence = optionalString(raw["evidence"]);
  return {
    certainty:
      certainty === "none" || certainty === "completed" || certainty === "unknown"
        ? certainty
        : "unknown",
    ...(evidence !== undefined ? { evidence } : {}),
  };
}

function parseCleanup(value: unknown): CancelCleanup {
  const raw = isRecord(value) ? value : {};
  const outcome = raw["outcome"];
  return {
    outcome:
      outcome === "completed" ||
      outcome === "failed" ||
      outcome === "skipped" ||
      outcome === "timed_out"
        ? outcome
        : "skipped",
  };
}

function parseWorker(value: unknown): CancelWorkerAck | undefined {
  if (!isRecord(value)) return undefined;
  return {
    pid: typeof value["pid"] === "string" ? value["pid"] : "",
    version: toNumber(value["version"]),
    effect: parseEffect(value["effect"]),
    cleanup: parseCleanup(value["cleanup"]),
    acknowledgedAt: toNumber(value["acknowledgedAt"]),
  };
}

function parseChildren(value: unknown): CancelChildSummary[] {
  if (!Array.isArray(value)) return [];
  const children: CancelChildSummary[] = [];
  for (const entry of value) {
    if (!isRecord(entry) || typeof entry["id"] !== "string") continue;
    const cancelId = optionalString(entry["cancelId"]);
    const stage = optionalString(entry["stage"]);
    children.push({
      id: entry["id"],
      state: typeof entry["state"] === "string" ? entry["state"] : "",
      canceled: entry["canceled"] === true,
      ...(cancelId !== undefined ? { cancelId } : {}),
      ...(stage !== undefined ? { stage } : {}),
    });
  }
  return children;
}

function parseDetached(value: unknown): CancelDetachedSummary[] {
  if (!Array.isArray(value)) return [];
  const detached: CancelDetachedSummary[] = [];
  for (const entry of value) {
    if (!isRecord(entry) || typeof entry["id"] !== "string") continue;
    detached.push({
      id: entry["id"],
      state: typeof entry["state"] === "string" ? entry["state"] : "",
    });
  }
  return detached;
}

function parseReconciliation(value: unknown): CancelReconciliation | undefined {
  if (!isRecord(value)) return undefined;
  const outcome = value["outcome"];
  return {
    outcome:
      outcome === "no_effect" ||
      outcome === "effect_kept" ||
      outcome === "effect_reverted"
        ? outcome
        : "no_effect",
    evidence: typeof value["evidence"] === "string" ? value["evidence"] : "",
    reconciledAt: toNumber(value["reconciledAt"]),
  };
}

/** Parses a NATS or Connect cancellation record into the public shape. */
export function parseCancellationRecord(value: unknown): CancellationRecord {
  if (!isRecord(value)) {
    throw new TypeError("cancellation record must be an object");
  }
  if (
    typeof value["id"] !== "string" ||
    typeof value["cancelId"] !== "string" ||
    typeof value["rootId"] !== "string" ||
    typeof value["rootCancelId"] !== "string"
  ) {
    throw new TypeError("cancellation record is missing its identity fields");
  }
  const stage = value["stage"];
  const winner = value["winner"];
  const lease = parseLease(value["lease"]);
  const worker = parseWorker(value["worker"]);
  const reconciliation = parseReconciliation(value["reconciliation"]);
  const workerObservedAt = optionalNumber(value["workerObservedAt"]);
  const acknowledgedAt = optionalNumber(value["acknowledgedAt"]);
  const reconciledAt = optionalNumber(value["reconciledAt"]);
  const settledAt = optionalNumber(value["settledAt"]);
  const ackDigest = optionalString(value["ackDigest"]);
  const reconcileDigest = optionalString(value["reconcileDigest"]);
  return {
    id: value["id"],
    cancelId: value["cancelId"],
    rootId: value["rootId"],
    rootCancelId: value["rootCancelId"],
    stage:
      stage === "accepted" ||
      stage === "worker_observed" ||
      stage === "acknowledged" ||
      stage === "reconciled"
        ? stage
        : "accepted",
    winner:
      winner === "canceled" || winner === "completed_before_cancel"
        ? winner
        : "canceled",
    reason: parseReason(value["reason"]),
    ...(lease !== undefined ? { lease } : {}),
    ...(worker !== undefined ? { worker } : {}),
    effect: parseEffect(value["effect"]),
    children: parseChildren(value["children"]),
    detached: parseDetached(value["detached"]),
    childrenTruncated: value["childrenTruncated"] === true,
    detachedTruncated: value["detachedTruncated"] === true,
    acceptedAt: toNumber(value["acceptedAt"]),
    ...(workerObservedAt !== undefined ? { workerObservedAt } : {}),
    ...(acknowledgedAt !== undefined ? { acknowledgedAt } : {}),
    ...(reconciledAt !== undefined ? { reconciledAt } : {}),
    ...(reconciliation !== undefined ? { reconciliation } : {}),
    rootState:
      typeof value["rootState"] === "string"
        ? (value["rootState"] as DurablePromise["state"])
        : "pending",
    ...(settledAt !== undefined ? { settledAt } : {}),
    intentDigest:
      typeof value["intentDigest"] === "string" ? value["intentDigest"] : "",
    ...(ackDigest !== undefined ? { ackDigest } : {}),
    ...(reconcileDigest !== undefined ? { reconcileDigest } : {}),
  };
}

export function parseCancellationNotice(value: unknown): CancellationNotice {
  if (!isRecord(value)) {
    throw new TypeError("cancellation notice must be an object");
  }
  if (typeof value["id"] !== "string") {
    throw new TypeError("cancellation notice is missing its run id");
  }
  const stage = value["stage"];
  const lease = parseLease(value["lease"]);
  const workerObservedAt = optionalNumber(value["workerObservedAt"]);
  return {
    id: value["id"],
    cancelId: typeof value["cancelId"] === "string" ? value["cancelId"] : "",
    stage:
      stage === "accepted" ||
      stage === "worker_observed" ||
      stage === "acknowledged" ||
      stage === "reconciled"
        ? stage
        : "accepted",
    reason: parseReason(value["reason"]),
    ...(lease !== undefined ? { lease } : {}),
    effect: parseEffect(value["effect"]),
    acceptedAt: toNumber(value["acceptedAt"]),
    ...(workerObservedAt !== undefined ? { workerObservedAt } : {}),
  };
}

export function parseCancellationNotices(value: unknown): CancellationNotice[] {
  if (!Array.isArray(value)) return [];
  return value.map(parseCancellationNotice);
}

// ---- Request data and transport ----

function validateText(
  name: string,
  value: string,
  maximum: number,
  allowEmpty: boolean,
): string {
  if (typeof value !== "string") {
    throw new TypeError(`${name} must be a string`);
  }
  if (!allowEmpty) {
    if (value.length === 0) {
      throw new RangeError(`${name} must not be empty`);
    }
  }
  if (value.includes("\u0000")) {
    throw new RangeError(`${name} must not contain null bytes`);
  }
  if (new TextEncoder().encode(value).length > maximum) {
    throw new RangeError(`${name} must be at most ${maximum} bytes`);
  }
  return value;
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function resultFromResponse(
  response: ResponseEnvelope<unknown>,
): CancellationReadResult {
  const data = response.data;
  if (typeof data !== "object" || data === null) {
    throw new TypeError("cancellation response has no data");
  }
  const record = parseCancellationRecord(
    (data as Record<string, unknown>)["cancellation"],
  );
  const promise = (data as Record<string, unknown>)["promise"] as
    | DurablePromise
    | undefined;
  if (promise === undefined) {
    throw new TypeError("cancellation response has no root promise");
  }
  return { cancellation: record, promise, record };
}

async function sendWithRetry<D, R>(
  network: Network,
  kind: string,
  data: D,
): Promise<ResponseEnvelope<R>> {
  let delay = 10;
  for (let attempt = 0; attempt < CANCEL_SEND_ATTEMPTS; attempt++) {
    const env: RequestEnvelope<D> = {
      kind,
      head: { corrId: "", version: "" },
      data,
    };
    try {
      return await network.send<D, R>(env);
    } catch (error) {
      const mapped = mapCancellationError(error, kind);
      if (mapped !== undefined) throw mapped;
      if (attempt + 1 >= CANCEL_SEND_ATTEMPTS) throw error;
      if (!isInfrastructureError(error)) {
        throw error;
      }
    }
    await sleep(delay);
    delay = Math.min(delay * 2, 100);
  }
  throw new Error("unreachable cancellation retry state");
}

async function retainedRecord(
  network: Network,
  id: string,
): Promise<CancellationRecord | undefined> {
  try {
    return (await new CancellationNamespace(network).get(id)).cancellation;
  } catch {
    return undefined;
  }
}

/** Client operation namespace for durable run cancellation. */
export class CancellationNamespace {
  constructor(
    private readonly network: Network,
    private readonly codec?: import("./codec.js").Codec,
  ) {}

  private assertProtectedWrite(): void {
    if (this.codec?.protected === true) {
      throw new UnsupportedEnvelope({
        reason: "forbidden_clear_metadata",
        origin: this.codec.origin,
        field: "value",
      });
    }
  }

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
    this.assertProtectedWrite();
    const options: CancelRunOptions =
      typeof optionsOrCode === "string"
        ? {
            code: optionsOrCode,
            ...(detail !== undefined ? { detail } : {}),
            ...(requester !== undefined ? { requester } : {}),
            ...(cancelId !== undefined ? { cancelId } : {}),
          }
        : optionsOrCode;
    const resolvedCancelId = validateText(
      "cancelId",
      options.cancelId ?? randomBytes(16).toString("hex"),
      256,
      false,
    );
    const code = validateText("code", options.code, 64, false);
    const reasonDetail = validateText(
      "detail",
      options.detail ?? "",
      1024,
      true,
    );
    const data: Record<string, unknown> = {
      id,
      cancelId: resolvedCancelId,
      reason: {
        version: CANCEL_REASON_VERSION,
        code,
        detail: reasonDetail,
      },
    };
    if (options.requester !== undefined) {
      data["requester"] = validateText(
        "requester",
        options.requester,
        256,
        true,
      );
    }
    try {
      const response = await sendWithRetry<Record<string, unknown>, unknown>(
        this.network,
        "cancel.request",
        data,
      );
      const result = resultFromResponse(response);
      return {
        ...result,
        created: (response.data as Record<string, unknown>)["created"] === true,
      };
    } catch (error) {
      if (error instanceof CancelIdConflictError) {
        if (error.record === undefined) {
          const record = await retainedRecord(this.network, id);
          if (record !== undefined) {
            throw new CancelIdConflictError({
              status: error.status,
              kind: error.kind,
              data: error.data,
              cancellation: record,
              cause: error,
            });
          }
        }
      }
      throw error;
    }
  }

  /** Alias matching the wire operation name. */
  async request(id: string, options: CancelRunOptions): Promise<CancelRunResult>;
  async request(
    id: string,
    code: string,
    detail?: string,
    requester?: string,
    cancelId?: string,
  ): Promise<CancelRunResult>;
  async request(
    id: string,
    optionsOrCode: CancelRunOptions | string,
    detail?: string,
    requester?: string,
    cancelId?: string,
  ): Promise<CancelRunResult> {
    return typeof optionsOrCode === "string"
      ? this.cancel(id, optionsOrCode, detail, requester, cancelId)
      : this.cancel(id, optionsOrCode);
  }

  async get(id: string): Promise<CancellationReadResult> {
    const response = await sendWithRetry<{ id: string }, unknown>(
      this.network,
      "cancel.get",
      { id },
    );
    return resultFromResponse(response);
  }

  async reconcile(
    id: string,
    options: ReconcileCancellationOptions,
  ): Promise<CancellationReadResult>;
  async reconcile(
    id: string,
    outcome: ReconcileOutcome,
    evidence?: string,
  ): Promise<CancellationReadResult>;
  async reconcile(
    id: string,
    optionsOrOutcome: ReconcileCancellationOptions | ReconcileOutcome,
    evidence?: string,
  ): Promise<CancellationReadResult> {
    this.assertProtectedWrite();
    const options: ReconcileCancellationOptions =
      typeof optionsOrOutcome === "string"
        ? {
            outcome: optionsOrOutcome,
            ...(evidence !== undefined ? { evidence } : {}),
          }
        : optionsOrOutcome;
    const outcomes: readonly string[] = [
      "no_effect",
      "effect_kept",
      "effect_reverted",
    ];
    if (!outcomes.includes(options.outcome)) {
      throw new RangeError(
        `unknown reconciliation outcome: ${String(options.outcome)}`,
      );
    }
    const data = {
      id,
      outcome: options.outcome,
      evidence: validateText("evidence", options.evidence ?? "", 2048, true),
    };
    try {
      const response = await sendWithRetry<typeof data, unknown>(
        this.network,
        "cancel.reconcile",
        data,
      );
      return resultFromResponse(response);
    } catch (error) {
      if (error instanceof ReconcileConflictError) {
        if (error.record === undefined) {
          const record = await retainedRecord(this.network, id);
          if (record !== undefined) {
            throw new ReconcileConflictError({
              status: error.status,
              kind: error.kind,
              data: error.data,
              cancellation: record,
              cause: error,
            });
          }
        }
      }
      throw error;
    }
  }
}

export interface CancellationAckData {
  id: string;
  pid: string;
  version: number;
  effect: CancelEffect;
  cleanup: CancelCleanup;
}

/** Reads a cancellation for late discovery; not_found is a normal result. */
export async function getCancellationForLease(
  network: Network,
  id: string,
): Promise<CancellationReadResult | undefined> {
  try {
    const env: RequestEnvelope<{ id: string }> = {
      kind: "cancel.get",
      head: { corrId: "", version: "" },
      data: { id },
    };
    const response = await network.send<{ id: string }, unknown>(env);
    return resultFromResponse(response);
  } catch (error) {
    const mapped = mapCancellationError(error, "cancel.get");
    if (mapped instanceof CancellationError) {
      if (mapped.code === "not_found") return undefined;
    }
    throw error;
  }
}

/**
 * Sends the worker acknowledgement. Transport failures retry the identical
 * body; an engine conflict is logged and never retried.
 */
export async function sendCancellationAck(
  network: Network,
  ack: CancellationAckData,
): Promise<void> {
  const data: CancellationAckData = {
    id: ack.id,
    pid: ack.pid,
    version: ack.version,
    effect: {
      certainty: ack.effect.certainty,
      ...(ack.effect.evidence !== undefined
        ? { evidence: ack.effect.evidence }
        : {}),
    },
    cleanup: { outcome: ack.cleanup.outcome },
  };
  const env: RequestEnvelope<CancellationAckData> = {
    kind: "cancel.ack",
    head: { corrId: "", version: "" },
    data,
  };
  let delay = 10;
  for (let attempt = 0; attempt < CANCEL_SEND_ATTEMPTS; attempt++) {
    try {
      await network.send(env);
      return;
    } catch (error) {
      const mapped = mapCancellationError(error, "cancel.ack");
      if (mapped instanceof AckConflictError) {
        console.warn(
          `[worker] cancellation acknowledgement conflict run_id=${ack.id}: ${mapped.message}`,
        );
        return;
      }
      if (mapped !== undefined) {
        console.warn(
          `[worker] cancellation acknowledgement refused run_id=${ack.id}: ${mapped.message}`,
        );
        return;
      }
      if (attempt + 1 >= CANCEL_SEND_ATTEMPTS) {
        console.warn(
          `[worker] cancellation acknowledgement failed run_id=${ack.id}: ${
            error instanceof Error ? error.message : String(error)
          }`,
        );
        return;
      }
      if (!isInfrastructureError(error)) {
        console.warn(
          `[worker] cancellation acknowledgement failed run_id=${ack.id}: ${
            error instanceof Error ? error.message : String(error)
          }`,
        );
        return;
      }
    }
    await sleep(delay);
    delay = Math.min(delay * 2, 100);
  }
}
