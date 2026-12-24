/**
 * Durable run compensation records, identities, and client operations.
 *
 * The engine owns the durable record. A workflow declares a plan, executes
 * each action as an ordinary recorded child, and reports the observed
 * outcome. The engine never invokes application undo logic.
 */

import { createHash } from "node:crypto";
import { defaultCodec, isProtectedCodec, type Codec } from "./codec.js";
import { UnsupportedEnvelope } from "./errors.js";
import { KEY_ALIAS_HEADER } from "./protection.js";
import type { Context } from "./context.js";
import type { RetryPolicy } from "./retry.js";
import type {
  DurablePromise,
  RequestEnvelope,
  ResponseEnvelope,
  Value,
} from "./wire.js";

export const COMPENSATION_CAPABILITY = "run.compensation.v1";
export const RUN_COMPENSATION_CAPABILITY = COMPENSATION_CAPABILITY;
export const COMPENSATION_RECORD_VERSION = 1;

export const COMPENSATION_MAX_ACTIONS = 256;
export const COMPENSATION_ACTION_ID_MAX_BYTES = 256;
export const COMPENSATION_TARGET_CHILD_ID_MAX_BYTES = 512;
export const COMPENSATION_GROUP_MAX_BYTES = 128;
export const COMPENSATION_EXTERNAL_WAIT_ID_MAX_BYTES = 512;
export const COMPENSATION_WAIT_REASON_MAX_BYTES = 1024;
export const COMPENSATION_EVIDENCE_MAX_BYTES = 2048;
export const COMPENSATION_MAX_ALLOWED_RESOLUTIONS = 16;
export const COMPENSATION_RESOLUTION_MAX_BYTES = 64;

const COMPENSATION_UNKNOWN_HEADER = "workflow:compensation-outcome";
const COMPENSATION_UNKNOWN_EVIDENCE_HEADER =
  "workflow:compensation-evidence";

export type CompensationPhase =
  | "declared"
  | "running"
  | "waiting"
  | "needs_intervention"
  | "completed"
  | "compensation_failed"
  | "interrupted";

export type CompensationOutcome =
  | "completed"
  | "compensation_failed"
  | "interrupted";

export type CompensationActionOutcome = "completed" | "failed" | "unknown";

/**
 * Outcome an operator can record with a resolution. A resolution settles
 * uncertainty, so it cannot record `unknown`.
 */
export type CompensationResolutionOutcome = Exclude<
  CompensationActionOutcome,
  "unknown"
>;

export type CompensationActionState =
  | "not_started"
  | "in_progress"
  | "completed"
  | "failed"
  | "unknown";

export type CompensationInterventionStatus = "open" | "resolved";

/**
 * Throw from a compensation action when its external effect cannot be
 * classified. The action is recorded as unknown and requires intervention.
 */
export class CompensationActionUnknownError extends Error {
  readonly evidence: string | undefined;

  constructor(message: string, evidence?: string) {
    super(message);
    this.name = "CompensationActionUnknownError";
    this.evidence = evidence;
  }
}

export function compensationUnknownValue(evidence?: string): Value {
  return {
    headers: {
      [COMPENSATION_UNKNOWN_HEADER]: "unknown",
      ...(evidence !== undefined && evidence !== ""
        ? {
            [COMPENSATION_UNKNOWN_EVIDENCE_HEADER]: validateText(
              "evidence",
              evidence,
              COMPENSATION_EVIDENCE_MAX_BYTES,
              true,
            ),
          }
        : {}),
    },
  };
}

export function isCompensationUnknownValue(value: Value | undefined): boolean {
  return value?.headers?.[COMPENSATION_UNKNOWN_HEADER] === "unknown";
}

export function compensationUnknownEvidence(
  value: Value | undefined,
): string | undefined {
  const evidence = value?.headers?.[COMPENSATION_UNKNOWN_EVIDENCE_HEADER];
  return typeof evidence === "string" && evidence !== "" ? evidence : undefined;
}

/** Build the sealed failure object that marks an unknown compensation action. */
export function compensationUnknownFailure(
  message: string,
  evidence?: string,
): Record<string, unknown> {
  const checked = validateCompensationEvidence(evidence);
  return {
    name: "CompensationActionUnknownError",
    message,
    detail: {
      compensationOutcome: "unknown",
      ...(checked !== undefined ? { evidence: checked } : {}),
    },
  };
}

export interface CompensationUnknownMarker {
  readonly unknown: boolean;
  readonly evidence?: string;
}

/** Reads the unknown marker only from an authenticated, decoded failure. */
export function compensationUnknownFromFailure(
  value: unknown,
): CompensationUnknownMarker {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return { unknown: false };
  }
  const detail = (value as Record<string, unknown>)["detail"];
  if (typeof detail !== "object" || detail === null || Array.isArray(detail)) {
    return { unknown: false };
  }
  if ((detail as Record<string, unknown>)["compensationOutcome"] !== "unknown") {
    return { unknown: false };
  }
  const evidence = markerEvidence((detail as Record<string, unknown>)["evidence"]);
  return evidence !== undefined ? { unknown: true, evidence } : { unknown: true };
}

export function validateCompensationEvidence(
  evidence: string | undefined,
): string | undefined {
  if (evidence === undefined || evidence === "") return undefined;
  return validateText(
    "evidence",
    evidence,
    COMPENSATION_EVIDENCE_MAX_BYTES,
    true,
  );
}

function markerEvidence(value: unknown): string | undefined {
  if (typeof value !== "string" || value === "") return undefined;
  try {
    return validateText(
      "evidence",
      value,
      COMPENSATION_EVIDENCE_MAX_BYTES,
      true,
    );
  } catch {
    return undefined;
  }
}

export interface CompensationFailure {
  readonly childId?: string;
  readonly value: Value;
}

export interface CompensationFailureInput {
  readonly childId?: string;
  readonly value: Value;
}

export interface CompensationActionReportRecord {
  readonly outcome: CompensationActionOutcome;
  readonly failure?: CompensationFailure;
  readonly evidence?: string;
  readonly pid: string;
  readonly version: number;
  readonly reportedAt: number;
}

export interface CompensationAction {
  readonly actionId: string;
  readonly targetChildId: string;
  readonly compensationChildId: string;
  readonly declarationIndex: number;
  readonly order: number;
  readonly group?: string;
  readonly state: CompensationActionState;
  readonly outcome?: CompensationActionOutcome;
  readonly failure?: CompensationFailure;
  readonly evidence?: string;
  readonly started: boolean;
  readonly reports: readonly CompensationActionReportRecord[];
  readonly reportedAt?: number;
  readonly externalWaitId?: string;
  readonly waitReason?: string;
  readonly allowedResolutions?: readonly string[];
}

export interface CompensationIntervention {
  readonly actionId: string;
  readonly failure: CompensationFailure;
  readonly evidence?: string;
  readonly allowedResolutions: readonly string[];
  readonly externalWaitId?: string;
  readonly status: CompensationInterventionStatus;
  readonly openedAt: number;
  readonly resolution?: string;
  readonly resolutionEvidence?: string;
  readonly resolvedAt?: number;
  readonly intentDigest: string;
  readonly resolutionDigest?: string;
}

export interface CompensationRecord {
  readonly version: number;
  readonly id: string;
  readonly phase: CompensationPhase;
  readonly outcome?: CompensationOutcome;
  readonly originalFailure: CompensationFailure;
  readonly actions: readonly CompensationAction[];
  readonly intervention?: CompensationIntervention;
  readonly interventions: readonly CompensationIntervention[];
  readonly blockingActionId?: string;
  readonly externalWaitId?: string;
  readonly waitReason?: string;
  readonly intentDigest: string;
  readonly createdAt: number;
  readonly updatedAt: number;
  readonly terminalAt?: number;
  readonly rootState: DurablePromise["state"];
  readonly settledAt?: number;
}

export interface CompensationReadResult {
  readonly compensation: CompensationRecord;
  readonly promise: DurablePromise;
  /** Alias for compensation, matching the cancellation read shape. */
  readonly record: CompensationRecord;
}

export interface CompensationBeginResult extends CompensationReadResult {
  readonly created: boolean;
}

export interface CompensationResolutionResult extends CompensationReadResult {
  readonly actionId: string;
  readonly resolution: string;
  readonly actionOutcome?: CompensationResolutionOutcome;
  readonly intervention: CompensationIntervention;
}

export interface CompensationActionInput {
  readonly actionId: string;
  readonly targetChildId: string;
  readonly order?: number;
  readonly group?: string;
}

export interface BeginCompensationOptions {
  readonly pid: string;
  readonly version: number;
  readonly originalFailure: CompensationFailureInput;
  readonly actions: readonly CompensationActionInput[];
  readonly recordVersion?: number;
}

export interface ReportCompensationActionOptions {
  readonly pid: string;
  readonly version: number;
  readonly actionId: string;
  readonly outcome?: CompensationActionOutcome;
  readonly failure?: CompensationFailureInput;
  readonly evidence?: string;
  readonly externalWaitId?: string;
  readonly waitReason?: string;
  readonly allowedResolutions?: readonly string[];
}

export interface OpenCompensationInterventionOptions {
  readonly pid: string;
  readonly version: number;
  readonly actionId: string;
  readonly failure: CompensationFailureInput;
  readonly evidence?: string;
  readonly allowedResolutions?: readonly string[];
  readonly externalWaitId?: string;
}

export interface ResolveCompensationOptions {
  readonly actionId: string;
  readonly resolution: string;
  readonly evidence?: string;
  readonly actionOutcome?: CompensationResolutionOutcome;
}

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

function utf8Bytes(value: string): number {
  return new TextEncoder().encode(value).length;
}

function validateText(
  name: string,
  value: string,
  maximum: number,
  allowEmpty: boolean,
): string {
  if (typeof value !== "string") {
    throw new TypeError(`${name} must be a string`);
}
  if (!allowEmpty && value.length === 0) {
    throw new RangeError(`${name} must not be empty`);
  }
  if (value.includes("\u0000")) {
    throw new RangeError(`${name} must not contain null bytes`);
  }
  if (utf8Bytes(value) > maximum) {
    throw new RangeError(`${name} must be at most ${maximum} bytes`);
  }
  return value;
}

function updatePart(hash: ReturnType<typeof createHash>, value: string): void {
  const bytes = Buffer.from(value, "utf8");
  const length = Buffer.alloc(8);
  length.writeBigUInt64LE(BigInt(bytes.length));
  hash.update(length);
  hash.update(bytes);
}

/**
 * Stable action identity derived from run, compensated child, and action key.
 * Attempt, lease, and worker identity are deliberately absent.
 */
export function compensationActionId(
  runId: string,
  targetChildId: string,
  actionKey: string,
): string {
  const hash = createHash("sha256");
  hash.update("compensation-action-v1\0", "utf8");
  updatePart(hash, runId);
  updatePart(hash, targetChildId);
  updatePart(hash, actionKey);
  return `compensation-action-v1:${hash.digest("hex")}`;
}

/** Reserved recorded-child id for one run and action. */
export function compensationChildId(runId: string, actionId: string): string {
  const hash = createHash("sha256");
  hash.update("compensation-child-v1\0", "utf8");
  updatePart(hash, runId);
  updatePart(hash, actionId);
  return `${runId}/compensation/${hash.digest("hex")}`;
}

export function validateCompensationActionId(actionId: string): string {
  return validateText(
    "actionId",
    actionId,
    COMPENSATION_ACTION_ID_MAX_BYTES,
    false,
  );
}

export function validateCompensationActionInput(
  action: CompensationActionInput,
): CompensationActionInput {
  validateCompensationActionId(action.actionId);
  validateText(
    "targetChildId",
    action.targetChildId,
    COMPENSATION_TARGET_CHILD_ID_MAX_BYTES,
    false,
  );
  if (action.order !== undefined) {
    if (!Number.isSafeInteger(action.order) || action.order < 0) {
      throw new RangeError("order must be a non-negative safe integer");
    }
  }
  if (action.group !== undefined) {
    validateText("group", action.group, COMPENSATION_GROUP_MAX_BYTES, true);
  }
  return action;
}

export function validateCompensationActions(
  actions: readonly CompensationActionInput[],
): void {
  if (actions.length > COMPENSATION_MAX_ACTIONS) {
    throw new RangeError(
      `compensation plan must contain at most ${COMPENSATION_MAX_ACTIONS} actions`,
    );
  }
  for (const action of actions) {
    validateCompensationActionInput(action);
  }
}

function validateAllowedResolutions(values: readonly string[] | undefined): void {
  if (values === undefined) return;
  if (values.length > COMPENSATION_MAX_ALLOWED_RESOLUTIONS) {
    throw new RangeError(
      `allowedResolutions must contain at most ${COMPENSATION_MAX_ALLOWED_RESOLUTIONS} entries`,
    );
  }
  for (const value of values) {
    validateText(
      "allowedResolutions entry",
      value,
      COMPENSATION_RESOLUTION_MAX_BYTES,
      false,
    );
  }
}

function parseValue(value: unknown): Value {
  if (!isRecord(value)) return {};
  const parsed: { headers?: Record<string, string>; data?: string } = {};
  if (typeof value["data"] === "string") parsed.data = value["data"];
  if (isRecord(value["headers"])) {
    const headers: Record<string, string> = {};
    for (const [key, entry] of Object.entries(value["headers"])) {
      if (typeof entry === "string") headers[key] = entry;
    }
    parsed.headers = headers;
  }
  return parsed;
}

function parseFailure(value: unknown, required: boolean): CompensationFailure {
  if (!isRecord(value)) {
    if (required) throw new TypeError("compensation failure must be an object");
    return { value: {} };
  }
  const childId = optionalString(value["childId"]);
  return {
    ...(childId !== undefined && childId !== "" ? { childId } : {}),
    value: parseValue(value["value"]),
  };
}

function parseActionReport(value: unknown): CompensationActionReportRecord | undefined {
  if (!isRecord(value)) return undefined;
  const outcome = value["outcome"];
  if (outcome !== "completed" && outcome !== "failed" && outcome !== "unknown") {
    return undefined;
  }
  const evidence = optionalString(value["evidence"]);
  const failure = value["failure"] === undefined
    ? undefined
    : parseFailure(value["failure"], false);
  return {
    outcome,
    ...(failure !== undefined ? { failure } : {}),
    ...(evidence !== undefined && evidence !== "" ? { evidence } : {}),
    pid: typeof value["pid"] === "string" ? value["pid"] : "",
    version: toNumber(value["version"]),
    reportedAt: toNumber(value["reportedAt"]),
  };
}

function parseAction(value: unknown): CompensationAction {
  if (!isRecord(value)) throw new TypeError("compensation action must be an object");
  if (typeof value["actionId"] !== "string") {
    throw new TypeError("compensation action is missing actionId");
  }
  if (typeof value["targetChildId"] !== "string") {
    throw new TypeError("compensation action is missing targetChildId");
  }
  if (typeof value["compensationChildId"] !== "string") {
    throw new TypeError("compensation action is missing compensationChildId");
  }
  const group = optionalString(value["group"]);
  const outcome = value["outcome"];
  const actionOutcome =
    outcome === "completed" || outcome === "failed" || outcome === "unknown"
      ? outcome
      : undefined;
  const failure = value["failure"] === undefined
    ? undefined
    : parseFailure(value["failure"], false);
  const evidence = optionalString(value["evidence"]);
  const externalWaitId = optionalString(value["externalWaitId"]);
  const waitReason = optionalString(value["waitReason"]);
  const allowedResolutions = Array.isArray(value["allowedResolutions"])
    ? value["allowedResolutions"].filter(
        (entry): entry is string => typeof entry === "string",
      )
    : undefined;
  const reports = Array.isArray(value["reports"])
    ? value["reports"]
        .map(parseActionReport)
        .filter((entry): entry is CompensationActionReportRecord => entry !== undefined)
    : [];
  return {
    actionId: value["actionId"],
    targetChildId: value["targetChildId"],
    compensationChildId: value["compensationChildId"],
    declarationIndex: toNumber(value["declarationIndex"]),
    order: toNumber(value["order"]),
    ...(group !== undefined && group !== "" ? { group } : {}),
    state:
      value["state"] === "in_progress" ||
      value["state"] === "completed" ||
      value["state"] === "failed" ||
      value["state"] === "unknown"
        ? value["state"]
        : "not_started",
    ...(actionOutcome !== undefined ? { outcome: actionOutcome } : {}),
    ...(failure !== undefined ? { failure } : {}),
    ...(evidence !== undefined && evidence !== "" ? { evidence } : {}),
    started: value["started"] === true,
    reports,
    ...(optionalNumber(value["reportedAt"]) !== undefined
      ? { reportedAt: optionalNumber(value["reportedAt"])! }
      : {}),
    ...(externalWaitId !== undefined && externalWaitId !== ""
      ? { externalWaitId }
      : {}),
    ...(waitReason !== undefined && waitReason !== ""
      ? { waitReason }
      : {}),
    ...(allowedResolutions !== undefined && allowedResolutions.length > 0
      ? { allowedResolutions }
      : {}),
  };
}

function parseIntervention(value: unknown): CompensationIntervention | undefined {
  if (!isRecord(value)) return undefined;
  if (typeof value["actionId"] !== "string") {
    throw new TypeError("compensation intervention is missing actionId");
  }
  const allowedResolutions = Array.isArray(value["allowedResolutions"])
    ? value["allowedResolutions"].filter(
        (entry): entry is string => typeof entry === "string",
      )
    : [];
  const evidence = optionalString(value["evidence"]);
  const externalWaitId = optionalString(value["externalWaitId"]);
  const resolution = optionalString(value["resolution"]);
  const resolutionEvidence = optionalString(value["resolutionEvidence"]);
  const resolvedAt = optionalNumber(value["resolvedAt"]);
  const resolutionDigest = optionalString(value["resolutionDigest"]);
  return {
    actionId: value["actionId"],
    failure: parseFailure(value["failure"], false),
    ...(evidence !== undefined && evidence !== "" ? { evidence } : {}),
    allowedResolutions,
    ...(externalWaitId !== undefined && externalWaitId !== ""
      ? { externalWaitId }
      : {}),
    status: value["status"] === "resolved" ? "resolved" : "open",
    openedAt: toNumber(value["openedAt"]),
    ...(resolution !== undefined ? { resolution } : {}),
    ...(resolutionEvidence !== undefined && resolutionEvidence !== ""
      ? { resolutionEvidence }
      : {}),
    ...(resolvedAt !== undefined ? { resolvedAt } : {}),
    intentDigest:
      typeof value["intentDigest"] === "string" ? value["intentDigest"] : "",
    ...(resolutionDigest !== undefined ? { resolutionDigest } : {}),
  };
}

/** Parses a NATS or Connect compensation record into the public shape. */
export function parseCompensationRecord(value: unknown): CompensationRecord {
  if (!isRecord(value)) {
    throw new TypeError("compensation record must be an object");
  }
  if (typeof value["id"] !== "string") {
    throw new TypeError("compensation record is missing id");
  }
  if (typeof value["phase"] !== "string") {
    throw new TypeError("compensation record is missing phase");
  }
  if (!Array.isArray(value["actions"])) {
    throw new TypeError("compensation record is missing actions");
  }
  const outcome = value["outcome"];
  const recordOutcome =
    outcome === "completed" ||
    outcome === "compensation_failed" ||
    outcome === "interrupted"
      ? outcome
      : undefined;
  const intervention = parseIntervention(value["intervention"]);
  const interventions = Array.isArray(value["interventions"])
    ? value["interventions"]
        .map(parseIntervention)
        .filter(
          (entry): entry is CompensationIntervention => entry !== undefined,
        )
    : intervention !== undefined
      ? [intervention]
      : [];
  const blockingActionId = optionalString(value["blockingActionId"]);
  const externalWaitId = optionalString(value["externalWaitId"]);
  const waitReason = optionalString(value["waitReason"]);
  const terminalAt = optionalNumber(value["terminalAt"]);
  const settledAt = optionalNumber(value["settledAt"]);
  return {
    version: toNumber(value["version"]),
    id: value["id"],
    phase: value["phase"] as CompensationPhase,
    ...(recordOutcome !== undefined ? { outcome: recordOutcome } : {}),
    originalFailure: parseFailure(value["originalFailure"], true),
    actions: value["actions"].map(parseAction),
    ...(intervention !== undefined ? { intervention } : {}),
    interventions,
    ...(blockingActionId !== undefined && blockingActionId !== ""
      ? { blockingActionId }
      : {}),
    ...(externalWaitId !== undefined && externalWaitId !== ""
      ? { externalWaitId }
      : {}),
    ...(waitReason !== undefined && waitReason !== "" ? { waitReason } : {}),
    intentDigest:
      typeof value["intentDigest"] === "string" ? value["intentDigest"] : "",
    createdAt: toNumber(value["createdAt"]),
    updatedAt: toNumber(value["updatedAt"]),
    ...(terminalAt !== undefined ? { terminalAt } : {}),
    rootState:
      typeof value["rootState"] === "string"
        ? (value["rootState"] as DurablePromise["state"])
        : "pending",
    ...(settledAt !== undefined ? { settledAt } : {}),
  };
}

function resultFromResponse(
  response: ResponseEnvelope<unknown>,
): CompensationReadResult {
  if (!isRecord(response.data)) {
    throw new TypeError("compensation response has no data");
  }
  const record = parseCompensationRecord(response.data["compensation"]);
  const promise = response.data["promise"];
  if (!isRecord(promise)) {
    throw new TypeError("compensation response has no root promise");
  }
  return {
    compensation: record,
    record,
    promise: promise as unknown as DurablePromise,
  };
}

function resolutionFromResult(
  result: CompensationReadResult,
  actionId: string,
  resolution: string,
  actionOutcome: CompensationResolutionOutcome | undefined,
): CompensationResolutionResult {
  const intervention = result.record.intervention;
  if (intervention === undefined) {
    throw new TypeError("compensation response has no intervention");
  }
  return {
    ...result,
    actionId,
    resolution,
    ...(actionOutcome !== undefined ? { actionOutcome } : {}),
    intervention,
  };
}

async function sendCompensation<D, R>(
  network: NetworkForCompensation,
  kind: string,
  data: D,
): Promise<ResponseEnvelope<R>> {
  const env: RequestEnvelope<D> = {
    kind,
    head: { corrId: "", version: "" },
    data,
  };
  return network.send<D, R>(env);
}

/** Minimal network surface used by the compensation client namespace. */
export interface NetworkForCompensation {
  send<D, R>(
    env: RequestEnvelope<D>,
    options?: { readonly signal?: AbortSignal | undefined },
  ): Promise<ResponseEnvelope<R>>;
}

/** Client operations for durable run compensation. */
export class CompensationNamespace {
  constructor(
    private readonly network: NetworkForCompensation,
    private readonly codec?: Codec,
  ) {}

  async begin(
    id: string,
    options: BeginCompensationOptions,
  ): Promise<CompensationBeginResult> {
    const recordVersion =
      options.recordVersion ?? COMPENSATION_RECORD_VERSION;
    if (!Number.isSafeInteger(recordVersion) || recordVersion < 1) {
      throw new RangeError("recordVersion must be a positive safe integer");
    }
    if (options.actions.length === 0) {
      throw new TypeError(
        "compensation begin requires at least one action; with nothing " +
          "to undo, raise the original failure instead",
      );
    }
    validateCompensationActions(options.actions);
    const originalFailure = await this.sealFailure(
      validateFailure(options.originalFailure, "originalFailure"),
      id,
      id,
    );
    const data = {
      id,
      pid: validateText("pid", options.pid, 256, false),
      version: validateLeaseVersion(options.version),
      recordVersion,
      originalFailure,
      actions: options.actions.map((action) => ({
        actionId: action.actionId,
        targetChildId: action.targetChildId,
        ...(action.order !== undefined ? { order: action.order } : {}),
        ...(action.group !== undefined ? { group: action.group } : {}),
      })),
    };
    try {
      const response = await sendCompensation<typeof data, unknown>(
        this.network,
        "compensation.begin",
        data,
      );
      const result = resultFromResponse(response);
      return {
        ...result,
        created: isRecord(response.data) && response.data["created"] === true,
      };
    } catch (error) {
      throw await this.mapError(error, "compensation.begin", id);
    }
  }

  async reportAction(
    id: string,
    options: ReportCompensationActionOptions,
  ): Promise<CompensationReadResult> {
    validateCompensationActionId(options.actionId);
    if (
      options.outcome !== undefined &&
      options.outcome !== "completed" &&
      options.outcome !== "failed" &&
      options.outcome !== "unknown"
    ) {
      throw new RangeError(`unknown compensation action outcome: ${String(options.outcome)}`);
    }
    const evidence = options.evidence === undefined
      ? undefined
      : validateText(
          "evidence",
          options.evidence,
          COMPENSATION_EVIDENCE_MAX_BYTES,
          true,
        );
    const externalWaitId = options.externalWaitId === undefined
      ? undefined
      : validateText(
          "externalWaitId",
          options.externalWaitId,
          COMPENSATION_EXTERNAL_WAIT_ID_MAX_BYTES,
          false,
        );
    const waitReason = options.waitReason === undefined
      ? undefined
      : validateText(
          "waitReason",
          options.waitReason,
          COMPENSATION_WAIT_REASON_MAX_BYTES,
          true,
        );
    validateAllowedResolutions(options.allowedResolutions);
    const failure = options.failure === undefined
      ? undefined
      : await this.sealFailure(validateFailure(options.failure, "failure"), id);
    const data = {
      id,
      pid: validateText("pid", options.pid, 256, false),
      version: validateLeaseVersion(options.version),
      actionId: options.actionId,
      ...(options.outcome !== undefined ? { outcome: options.outcome } : {}),
      ...(failure !== undefined ? { failure } : {}),
      ...(evidence !== undefined ? { evidence } : {}),
      ...(externalWaitId !== undefined ? { externalWaitId } : {}),
      ...(waitReason !== undefined ? { waitReason } : {}),
      ...(options.allowedResolutions !== undefined
        ? { allowedResolutions: [...options.allowedResolutions] }
        : {}),
    };
    try {
      const response = await sendCompensation<typeof data, unknown>(
        this.network,
        "compensation.action_report",
        data,
      );
      return resultFromResponse(response);
    } catch (error) {
      throw await this.mapError(error, "compensation.action_report", id);
    }
  }

  /** Alias matching the wire operation name. */
  async report(
    id: string,
    options: ReportCompensationActionOptions,
  ): Promise<CompensationReadResult> {
    return this.reportAction(id, options);
  }

  async openIntervention(
    id: string,
    options: OpenCompensationInterventionOptions,
  ): Promise<CompensationReadResult> {
    validateCompensationActionId(options.actionId);
    validateAllowedResolutions(options.allowedResolutions);
    const failure = await this.sealFailure(
      validateFailure(options.failure, "failure"),
      id,
    );
    const data = {
      id,
      pid: validateText("pid", options.pid, 256, false),
      version: validateLeaseVersion(options.version),
      actionId: options.actionId,
      failure,
      ...(options.evidence !== undefined
        ? {
            evidence: validateText(
              "evidence",
              options.evidence,
              COMPENSATION_EVIDENCE_MAX_BYTES,
              true,
            ),
          }
        : {}),
      ...(options.allowedResolutions !== undefined
        ? { allowedResolutions: [...options.allowedResolutions] }
        : {}),
      ...(options.externalWaitId !== undefined
        ? {
            externalWaitId: validateText(
              "externalWaitId",
              options.externalWaitId,
              COMPENSATION_EXTERNAL_WAIT_ID_MAX_BYTES,
              false,
            ),
          }
        : {}),
    };
    try {
      const response = await sendCompensation<typeof data, unknown>(
        this.network,
        "compensation.intervention_open",
        data,
      );
      return resultFromResponse(response);
    } catch (error) {
      throw await this.mapError(error, "compensation.intervention_open", id);
    }
  }

  async resolve(
    id: string,
    options: ResolveCompensationOptions,
  ): Promise<CompensationResolutionResult> {
    validateCompensationActionId(options.actionId);
    const resolution = validateText(
      "resolution",
      options.resolution,
      COMPENSATION_RESOLUTION_MAX_BYTES,
      false,
    );
    if (
      options.actionOutcome !== undefined &&
      options.actionOutcome !== "completed" &&
      options.actionOutcome !== "failed"
    ) {
      throw new RangeError(
        `resolution actionOutcome must be completed or failed: ${String(options.actionOutcome)}`,
      );
    }
    const data = {
      id,
      actionId: options.actionId,
      resolution,
      ...(options.evidence !== undefined
        ? {
            evidence: validateText(
              "evidence",
              options.evidence,
              COMPENSATION_EVIDENCE_MAX_BYTES,
              true,
            ),
          }
        : {}),
      ...(options.actionOutcome !== undefined
        ? { actionOutcome: options.actionOutcome }
        : {}),
    };
    try {
      const response = await sendCompensation<typeof data, unknown>(
        this.network,
        "compensation.resolve",
        data,
      );
      const result = resultFromResponse(response);
      return resolutionFromResult(
        result,
        options.actionId,
        resolution,
        options.actionOutcome,
      );
    } catch (error) {
      throw await this.mapError(error, "compensation.resolve", id);
    }
  }

  async get(id: string): Promise<CompensationReadResult> {
    try {
      const response = await sendCompensation<{ id: string }, unknown>(
        this.network,
        "compensation.get",
        { id },
      );
      return resultFromResponse(response);
    } catch (error) {
      throw await this.mapError(error, "compensation.get", id);
    }
  }

  private async mapError(
    error: unknown,
    kind: string,
    id: string,
  ): Promise<unknown> {
    const { mapCompensationError } = await import("./errors.js");
    let mapped = mapCompensationError(error, kind);
    if (mapped === undefined) return error;
    if (
      mapped.record === undefined &&
      kind !== "compensation.get" &&
      mapped.code !== "not_found"
    ) {
      try {
        const current = await this.get(id);
        mapped = mapCompensationError(error, kind, current.record) ?? mapped;
      } catch {
        // The original refusal is more useful than a failed enrichment read.
      }
    }
    return mapped;
  }

  private async sealFailure(
    failure: CompensationFailureInput,
    runId: string,
    boundPromiseId?: string,
  ): Promise<CompensationFailureInput> {
    const codec = this.codec;
    if (codec === undefined || !isProtectedCodec(codec)) return failure;
    const promiseId = boundPromiseId ?? failure.childId ?? runId;
    if (isSealedValue(failure.value)) {
      await codec.decodeAsync(failure.value, {
        promiseId,
        field: "value",
        outcome: "rejected",
      });
      return failure;
    }
    let logical: unknown;
    if (failure.value.data === undefined || failure.value.data === "") {
      logical = undefined;
    } else {
      try {
        logical = defaultCodec.decode(failure.value);
      } catch {
        throw new UnsupportedEnvelope({
          reason: "invalid_value",
          origin: codec.origin,
          field: "value",
          promiseId,
        });
      }
    }
    return {
      ...failure,
      value: await codec.encodeFailure(logical, {
        promiseId,
        field: "value",
        errorKind: "application",
      }),
    };
  }
}

function isSealedValue(value: Value): boolean {
  return typeof value.headers?.[KEY_ALIAS_HEADER] === "string" &&
    typeof value.data === "string" &&
    value.data !== "";
}

function validateLeaseVersion(version: number): number {
  if (!Number.isSafeInteger(version) || version < 0) {
    throw new RangeError("version must be a non-negative safe integer");
  }
  return version;
}

function validateFailure(
  failure: CompensationFailureInput,
  field: string,
): CompensationFailureInput {
  if (failure === undefined || failure === null) {
    throw new TypeError(`${field} is required`);
  }
  if (failure.childId !== undefined) {
    validateText(`${field}.childId`, failure.childId, COMPENSATION_TARGET_CHILD_ID_MAX_BYTES, false);
  }
  if (!isRecord(failure.value)) {
    throw new TypeError(`${field}.value must be an opaque Value`);
  }
  return failure;
}

export type CompensationActionHandler = (
  ctx: Context,
  ...args: unknown[]
) => unknown;

export interface CompensationActionOptions {
  readonly args?: readonly unknown[];
  readonly order?: number;
  readonly group?: string;
  readonly allowedResolutions?: readonly string[];
  /** Evidence retained with a completed, failed, or unknown report. */
  readonly evidence?:
    | string
    | ((observation: CompensationActionObservation) => string | undefined);
  /** Application retry policy for this compensation action. */
  readonly retry?: RetryPolicy;
  /** Overrides the registered function's idempotency for this action. */
  readonly idempotent?: boolean;
  /** Registered name when the function's runtime name is not stable. */
  readonly fnName?: string;
}

export interface CompensationActionObservation {
  readonly outcome: CompensationActionOutcome;
  readonly value?: unknown;
  readonly error?: unknown;
}

export interface CompensationActionDefinition extends CompensationActionOptions {
  readonly actionKey: string;
  readonly targetChildId: string;
  readonly run: CompensationActionHandler;
}

export interface ResolvedCompensationAction extends CompensationActionDefinition {
  readonly actionId: string;
}

function resolveAction(
  runId: string,
  action: CompensationActionDefinition,
): ResolvedCompensationAction {
  if (action.actionKey.length === 0) {
    throw new RangeError("actionKey must not be empty");
  }
  if (action.targetChildId.length === 0) {
    throw new RangeError("targetChildId must not be empty");
  }
  if (typeof action.run !== "function") {
    throw new TypeError("compensation action run must be a function");
  }
  if (typeof action.evidence === "string") {
    validateText(
      "evidence",
      action.evidence,
      COMPENSATION_EVIDENCE_MAX_BYTES,
      true,
    );
  }
  validateAllowedResolutions(action.allowedResolutions);
  const actionId = compensationActionId(
    runId,
    action.targetChildId,
    action.actionKey,
  );
  validateCompensationActionId(actionId);
  return { ...action, actionId };
}

/**
 * Immutable builder for a deterministic compensation plan.
 *
 * Actions run in reverse declaration order by default because the engine
 * assigns that order. `parallel(group, actions)` labels independent actions
 * so the runtime can execute them as one batch.
 */
export class CompensationPlan {
  constructor(
    private readonly definitions: readonly CompensationActionDefinition[] = [],
  ) {}

  static empty(): CompensationPlan {
    return new CompensationPlan([]);
  }

  static from(
    actions: readonly CompensationActionDefinition[],
  ): CompensationPlan {
    return new CompensationPlan([...actions]);
  }

  add(action: CompensationActionDefinition): CompensationPlan;
  add(
    actionKey: string,
    targetChildId: string,
    run: CompensationActionHandler,
    options?: CompensationActionOptions,
  ): CompensationPlan;
  add(
    actionOrKey: CompensationActionDefinition | string,
    targetChildId?: string,
    run?: CompensationActionHandler,
    options: CompensationActionOptions = {},
  ): CompensationPlan {
    const action: CompensationActionDefinition =
      typeof actionOrKey === "string"
        ? {
            actionKey: actionOrKey,
            targetChildId: targetChildId ?? "",
            run: run as CompensationActionHandler,
            ...options,
          }
        : actionOrKey;
    return new CompensationPlan([...this.definitions, action]);
  }

  parallel(
    group: string,
    actions: readonly CompensationActionDefinition[],
  ): CompensationPlan {
    validateText("group", group, COMPENSATION_GROUP_MAX_BYTES, true);
    return new CompensationPlan([
      ...this.definitions,
      ...actions.map((action) => ({ ...action, group })),
    ]);
  }

  /** Alias for parallel(). */
  group(
    group: string,
    actions: readonly CompensationActionDefinition[],
  ): CompensationPlan {
    return this.parallel(group, actions);
  }

  resolve(runId: string): readonly ResolvedCompensationAction[] {
    if (this.definitions.length > COMPENSATION_MAX_ACTIONS) {
      throw new RangeError(
        `compensation plan must contain at most ${COMPENSATION_MAX_ACTIONS} actions`,
      );
    }
    const resolved = this.definitions.map((action) => resolveAction(runId, action));
    validateCompensationActions(
      resolved.map((action) => ({
        actionId: action.actionId,
        targetChildId: action.targetChildId,
        ...(action.order !== undefined ? { order: action.order } : {}),
        ...(action.group !== undefined ? { group: action.group } : {}),
      })),
    );
    return resolved;
  }

  toJSON(): readonly CompensationActionDefinition[] {
    return this.definitions;
  }
}

export function compensationPlan(): CompensationPlan {
  return CompensationPlan.empty();
}

export type CompensationPlanLike =
  | CompensationPlan
  | readonly CompensationActionDefinition[];

export interface CompensateOptions {
  /** The application failure caught by the workflow. */
  readonly failure?: unknown;
  /** Child that produced the failure. Used to retain its exact opaque value. */
  readonly failureChildId?: string;
  /** Explicit original failure, when the caller already has the opaque value. */
  readonly originalFailure?: CompensationFailureInput;
  readonly allowedResolutions?: readonly string[];
}

export type CompensationRunStatus =
  | "completed"
  | "failed"
  | "needs_intervention"
  | "waiting"
  | "interrupted"
  | "open";

export interface CompensationResolutionView {
  readonly actionId: string;
  readonly resolution: string;
  readonly evidence?: string;
  readonly actionOutcome?: CompensationResolutionOutcome;
  readonly resolvedAt?: number;
}

export interface CompensationRunResult extends CompensationReadResult {
  readonly status: CompensationRunStatus;
  readonly phase: CompensationPhase;
  readonly needsIntervention?: CompensationIntervention;
  readonly resolution?: CompensationResolutionView;
}

export function compensationRunResult(
  result: CompensationReadResult,
): CompensationRunResult {
  const { record, promise } = result;
  const intervention = record.intervention;
  const openIntervention =
    intervention !== undefined && intervention.status === "open"
      ? intervention
      : undefined;
  const status: CompensationRunStatus =
    record.outcome === "completed"
      ? "completed"
      : record.outcome === "compensation_failed"
        ? "failed"
        : record.outcome === "interrupted"
          ? "interrupted"
          : openIntervention !== undefined
            ? "needs_intervention"
            : record.phase === "waiting"
              ? "waiting"
              : "open";
  const resolved =
    intervention?.status === "resolved" && intervention.resolution !== undefined
      ? {
          actionId: intervention.actionId,
          resolution: intervention.resolution,
          ...(intervention.resolutionEvidence !== undefined
            ? { evidence: intervention.resolutionEvidence }
            : {}),
          ...(intervention.resolvedAt !== undefined
            ? { resolvedAt: intervention.resolvedAt }
            : {}),
        }
      : undefined;
  return {
    ...result,
    status,
    phase: record.phase,
    ...(openIntervention !== undefined
      ? { needsIntervention: openIntervention }
      : {}),
    ...(resolved !== undefined ? { resolution: resolved } : {}),
  };
}
