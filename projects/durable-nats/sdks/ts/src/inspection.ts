import type { DurablePromise } from "./wire.js";
import type { CompensationRecord } from "./compensation.js";
import { KEY_ALIAS_HEADER, redactValue } from "./protection.js";

export type InspectionReasonKind =
  | "terminal"
  | "timer"
  | "approval"
  | "needs_intervention"
  | "interrupted"
  | "child"
  | "unknown";

export type InspectionReasonAction =
  | "none"
  | "wait_for_timer"
  | "settle_approval"
  | "resolve_intervention"
  | "reconcile_effect"
  | "inspect_child"
  | "check_workers"
  | "inspect_run";

export type InspectionReasonAuthority = "authoritative" | "observed" | "unknown";

export type InspectionChildKind = "call" | "detached" | "sleep" | "now" | "random" | "uuid" | "unknown";

export interface InspectionReason {
  kind: InspectionReasonKind;
  action: InspectionReasonAction;
  authority: InspectionReasonAuthority;
  detail: string;
  state?: string;
  outcome?: string;
  childId?: string;
  function?: string;
  waitId?: string;
  waitIds?: string[];
  timerId?: string;
  dueAt?: number;
  markerId?: string;
}

export interface InspectionRoot {
  id: string;
  state: string;
  function: string | null;
  createdAt: number;
  timeoutAt: number;
  value: string;
}

export interface ObservedChild {
  id: string;
  kind: InspectionChildKind;
  function?: string;
  state: string;
  errorKind?: string;
}

export interface ObservedTimer {
  id: string;
  state: string;
  dueAt: number;
}

export interface ObservedWait {
  id: string;
  awaiter: string;
  state: string;
  timeoutAt: number;
}

export interface ObservedInflight {
  markerId: string;
  childId: string;
  state: string;
}

export interface InspectionObservations {
  children: ObservedChild[];
  timers: ObservedTimer[];
  waits: ObservedWait[];
  inflight: ObservedInflight[];
  taskState?: string;
}

/**
 * A point-in-time explanation of a run. Root state and retained timer/wait
 * records are authoritative. `reason` is explicit `unknown` when retained
 * state does not include worker registrations or capacity.
 */
export interface RunInspection {
  root: InspectionRoot;
  observedAt: number;
  reason: InspectionReason;
  observations: InspectionObservations;
  /** Present when the run has a durable compensation record. */
  compensation?: CompensationRecord;
  missingEvidence: string[];
  truncated: boolean;
}

export interface InspectionSource {
  get(id: string): DurablePromise | undefined;
  callbacks: ReadonlyMap<string, readonly string[]>;
  taskState(id: string): string | undefined;
}

export interface InspectionBuildOptions {
  rootId: string;
  observedAt: number;
  source: InspectionSource;
  summarize?: (promise: DurablePromise) => string;
  /** Redact every Value because the origin is configured as protected. */
  protected?: boolean;
  /** Durable compensation record for the same run, when one exists. */
  compensation?: CompensationRecord;
}

const MAX_ENTRIES = 1000;
const MAX_INFLIGHT_PROBES = 64;
const TIMER_TAG = "workflow:timer";
const EXTERNAL_TAG = "workflow:external";
const MARKER_TAG = "workflow:marker";
const ERROR_HEADER = "workflow:error";

function functionName(promise: DurablePromise): string | undefined {
  const name = promise.tags["workflow:fn"] ?? promise.tags["workflow:target"];
  return name && name.length > 0 ? name : undefined;
}

function errorKind(promise: DurablePromise): string | undefined {
  return promise.value.headers?.[ERROR_HEADER];
}

function classify(promise: DurablePromise, detached: boolean): InspectionChildKind {
  if (promise.tags[TIMER_TAG] === "true") return "sleep";
  const name = functionName(promise);
  if (name === "durable-nats:now") return "now";
  if (name === "durable-nats:random") return "random";
  if (name === "durable-nats:uuid") return "uuid";
  if (name && detached) return "detached";
  if (name) return "call";
  return "unknown";
}

function childCandidates(
  rootId: string,
  seq: number,
  layout: "slash" | "dot" | null,
): Array<{ id: string; detached: boolean }> {
  const separators = layout === null ? ["/", "."] : [layout === "slash" ? "/" : "."];
  const out: Array<{ id: string; detached: boolean }> = [];
  for (const separator of separators) {
    out.push({ id: `${rootId}${separator}${seq}`, detached: false });
    out.push({ id: `${rootId}${separator}d${seq}`, detached: true });
  }
  return out;
}

function layoutOf(rootId: string, id: string): "slash" | "dot" | null {
  if (id.startsWith(`${rootId}/`)) return "slash";
  if (id.startsWith(`${rootId}.`)) return "dot";
  return null;
}

function approvalWaits(source: InspectionSource, rootId: string): ObservedWait[] {
  const dependencies = new Map<string, string[]>();
  for (const [awaited, awaiters] of source.callbacks) {
    for (const awaiter of awaiters) {
      const ids = dependencies.get(awaiter);
      if (ids) ids.push(awaited);
      else dependencies.set(awaiter, [awaited]);
    }
  }

  const waits: ObservedWait[] = [];
  const pending = [rootId];
  const visited = new Set<string>();
  while (pending.length > 0) {
    const awaiter = pending.pop()!;
    if (visited.has(awaiter)) continue;
    visited.add(awaiter);
    for (const id of dependencies.get(awaiter) ?? []) {
      const promise = source.get(id);
      if (promise?.state !== "pending") continue;
      if (promise.tags[EXTERNAL_TAG] === "true") {
        waits.push({ id, awaiter, state: promise.state, timeoutAt: promise.timeoutAt });
      }
      pending.push(id);
    }
  }
  return waits.sort((a, b) => compareStrings(a.id, b.id) || compareStrings(a.awaiter, b.awaiter));
}

function compareStrings(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}

function terminalReason(
  root: InspectionRoot,
  rootPromise: DurablePromise,
  protectedOrigin: boolean,
): InspectionReason {
  const storedErrorKind = protectedOrigin ? undefined : errorKind(rootPromise);
  const outcome =
    root.state === "resolved"
      ? "resolved"
      : root.state === "rejected" && storedErrorKind === "interrupted"
        ? "interrupted"
        : root.state === "rejected"
          ? "rejected"
          : root.state === "rejected_canceled"
            ? "canceled"
            : root.state === "rejected_timedout"
              ? "timed_out"
              : root.state;
  if (outcome === "interrupted") {
    return {
      kind: "terminal",
      action: "reconcile_effect",
      authority: "unknown",
      detail:
        "The root was classified as interrupted. Whether its external effect happened is unknown; reconcile it before retrying.",
      state: root.state,
      outcome,
    };
  }
  return {
    kind: "terminal",
    action: "none",
    authority: "authoritative",
    detail: "The root promise is terminal. Its retained state is authoritative.",
    state: root.state,
    outcome,
  };
}

/**
 * Builds the same read model as the engine's `run.inspect` operation. It only
 * reads promises, callback edges and task state; it never claims a fleet view.
 */
export function inspectRetained(opts: InspectionBuildOptions): RunInspection | undefined {
  const { source, rootId, observedAt } = opts;
  const rootPromise = source.get(rootId);
  if (!rootPromise) return undefined;

  const rootFunction = functionName(rootPromise) ?? null;
  const summarizerInput = opts.protected === true
    ? {
        ...rootPromise,
        param: redactValue(rootPromise.param, "param") as unknown as DurablePromise["param"],
        value: redactValue(rootPromise.value, "value") as unknown as DurablePromise["value"],
      }
    : rootPromise;
  const root: InspectionRoot = {
    id: rootPromise.id,
    state: rootPromise.state,
    function: rootFunction,
    createdAt: rootPromise.createdAt,
    timeoutAt: rootPromise.timeoutAt,
    value: opts.summarize?.(summarizerInput) ??
      summarizePromise(rootPromise, opts.protected === true),
  };
  const taskState = source.taskState(rootId);
  const observations: InspectionObservations = {
    children: [],
    timers: [],
    waits: [],
    inflight: [],
    ...(taskState !== undefined ? { taskState } : {}),
  };
  let truncated = false;
  let layout: "slash" | "dot" | null = null;
  let seq = 0;

  while (true) {
    const candidates = childCandidates(rootId, seq, layout);
    if (seq >= MAX_ENTRIES) {
      truncated ||= candidates.some((candidate) => source.get(candidate.id) !== undefined);
      break;
    }
    const found = candidates
      .map((candidate) => ({ candidate, promise: source.get(candidate.id) }))
      .find((entry) => entry.promise !== undefined);
    if (!found?.promise) break;

    layout = layout ?? layoutOf(rootId, found.candidate.id);
    const kind = classify(found.promise, found.candidate.detached);
    const fn = functionName(found.promise);
    const storedErrorKind = opts.protected === true ? undefined : errorKind(found.promise);
    observations.children.push({
      id: found.candidate.id,
      kind,
      ...(fn !== undefined ? { function: fn } : {}),
      state: found.promise.state,
      ...(storedErrorKind !== undefined ? { errorKind: storedErrorKind } : {}),
    });
    if (found.promise.state === "pending") {
      if (kind === "sleep") {
        observations.timers.push({
          id: found.candidate.id,
          state: found.promise.state,
          dueAt: found.promise.timeoutAt,
        });
      }
    }
    seq++;
  }

  if (rootPromise.state === "pending") {
    observations.waits = approvalWaits(source, rootId);
  }
  observations.timers.sort((a, b) => a.dueAt - b.dueAt);

  const collectInflight = (ownerId: string): void => {
    for (const separator of ["/", "."]) {
      for (let index = 0; index < MAX_INFLIGHT_PROBES; index++) {
        const markerId = `${ownerId}${separator}inflight${separator}${index}`;
        const marker = source.get(markerId);
        if (marker && marker.tags[MARKER_TAG] === "inflight") {
          if (marker.state === "pending") {
            observations.inflight.push({
              markerId,
              childId: ownerId,
              state: marker.state,
            });
          }
        } else {
          break;
        }
        if (index + 1 === MAX_INFLIGHT_PROBES) truncated = true;
      }
    }
  };

  if (rootPromise.state === "pending") {
    collectInflight(rootId);
    for (const child of observations.children) {
      if (child.state === "pending") collectInflight(child.id);
    }
  }
  observations.inflight.sort(
    (a, b) => compareStrings(a.childId, b.childId) || compareStrings(a.markerId, b.markerId),
  );

  const missingEvidence: string[] = [];
  let reason: InspectionReason;
  if (root.state !== "pending") {
    reason = terminalReason(root, rootPromise, opts.protected === true);
  } else if (observations.inflight[0]) {
    const inflight = observations.inflight[0];
    reason = {
      kind: "interrupted",
      action: "reconcile_effect",
      authority: "unknown",
      detail:
        "A non-idempotent effect has an in-flight marker and no recorded outcome. It may be running or interrupted; reconcile it before retrying.",
      childId: inflight.childId,
      markerId: inflight.markerId,
      state: inflight.state,
    };
  } else {
    const interruptedChild = observations.children.find(
      (child) => child.errorKind === "interrupted",
    );
    if (interruptedChild) {
      reason = {
        kind: "interrupted",
        action: "reconcile_effect",
        authority: "unknown",
        detail:
          "The effect was classified as interrupted. Whether the provider applied it is unknown; reconcile it before retrying.",
        childId: interruptedChild.id,
        ...(interruptedChild.function !== undefined
          ? { function: interruptedChild.function }
          : {}),
        state: interruptedChild.state,
      };
    } else {
      const wait = observations.waits[0];
      if (wait) {
        reason = {
          kind: "approval",
          action: "settle_approval",
          authority: "authoritative",
          detail:
            "A retained callback shows the run is waiting on an external approval. Settle the listed wait ID.",
          waitId: wait.id,
          waitIds: [...new Set(observations.waits.map((candidate) => candidate.id))],
          state: wait.state,
        };
      } else {
        const timer = observations.timers.find((candidate) => candidate.state === "pending");
        if (timer) {
          reason = {
            kind: "timer",
            action: "wait_for_timer",
            authority: "authoritative",
            detail:
              "A retained timer is pending. Wait until its due time; the engine owns the timer registration.",
            timerId: timer.id,
            dueAt: timer.dueAt,
            state: timer.state,
          };
        } else {
          const child = observations.children.find(
            (candidate) => candidate.state === "pending" && candidate.kind === "call",
          );
          if (child) {
            reason = {
              kind: "child",
              action: "inspect_child",
              authority: "observed",
              detail:
                "A journal child is pending. This observation does not prove it is the only or current blocker.",
              childId: child.id,
              ...(child.function !== undefined ? { function: child.function } : {}),
              state: child.state,
            };
          } else {
            reason = {
              kind: "unknown",
              action: rootFunction !== null ? "check_workers" : "inspect_run",
              authority: "unknown",
              detail:
                "Retained state does not identify the blocker. Worker registrations and capacity are not visible.",
            };
            missingEvidence.push("current wait edge", "worker registration and capacity");
          }
        }
      }
    }
  }

  return {
    root,
    observedAt,
    reason,
    observations,
    ...(opts.compensation !== undefined
      ? { compensation: opts.compensation }
      : {}),
    missingEvidence,
    truncated,
  };
}

/** Validates the envelope boundary before exposing the inspection to callers. */
export function parseRunInspection(value: unknown): RunInspection {
  if (!value || typeof value !== "object") {
    throw new Error("run.inspect returned a non-object response");
  }
  const candidate = value as Partial<RunInspection>;
  if (
    !candidate.root ||
    typeof candidate.root.id !== "string" ||
    typeof candidate.root.state !== "string" ||
    typeof candidate.observedAt !== "number" ||
    !candidate.reason ||
    typeof candidate.reason.kind !== "string" ||
    !candidate.observations ||
    !Array.isArray(candidate.observations.children) ||
    !Array.isArray(candidate.observations.timers) ||
    !Array.isArray(candidate.observations.waits) ||
    !Array.isArray(candidate.observations.inflight) ||
    !Array.isArray(candidate.missingEvidence) ||
    typeof candidate.truncated !== "boolean"
  ) {
    throw new Error("run.inspect returned a malformed response");
  }
  return candidate as RunInspection;
}

/** Matches the CLI's compact value summary without exposing raw payloads. */
export function summarizePromise(
  promise: DurablePromise,
  protectedOrigin = false,
): string {
  if (protectedOrigin) {
    return JSON.stringify(redactValue(promise.value, "value"));
  }
  if (promise.state === "pending") return "";
  if (promise.value.headers?.[KEY_ALIAS_HEADER] !== undefined) {
    return JSON.stringify(redactValue(promise.value, "value"));
  }
  let body = "";
  if (promise.value.data) {
    try {
      body = Buffer.from(promise.value.data, "base64").toString("utf8");
    } catch {
      body = promise.value.data;
    }
  }
  const flat = Array.from(body, (char) => (char < " " ? " " : char)).join("");
  const truncated = flat.length > 48 ? `${flat.slice(0, 45)}...` : flat;
  const kind = promise.value.headers?.[ERROR_HEADER];
  return kind ? `[${kind}] ${truncated}` : truncated;
}
