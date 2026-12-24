import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import {
  compensationChildId,
  LocalClock,
  LocalNetwork,
  type CompensationAction,
  type CompensationActionOutcome,
  type CompensationRecord,
  type Network,
} from "../src/index.js";
import {
  VERSION,
  type DurablePromise,
  type RequestEnvelope,
  type ResponseEnvelope,
  type Value,
} from "../src/wire.js";

const __dirname = dirname(fileURLToPath(import.meta.url));
const vectors = JSON.parse(
  readFileSync(
    join(__dirname, "../../../conformance/wire_vectors.json"),
    "utf8",
  ),
).compensationVectors as CompensationVector[];

interface CompensationVector {
  id: string;
  steps: Array<{
    kind: string;
    data: Record<string, unknown>;
    expect: Record<string, unknown>;
  }>;
}

interface VectorTask {
  id: string;
  state: "pending" | "acquired" | "fulfilled";
  version: number;
  pid?: string;
}

const DEFAULT_RESOLUTIONS = ["mark_completed", "mark_failed", "retry"];

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function failureOf(value: unknown): { childId?: string; value: Value } {
  if (!isRecord(value)) return { value: {} };
  const childId = value["childId"];
  return {
    ...(typeof childId === "string" && childId !== "" ? { childId } : {}),
    value: isRecord(value["value"]) ? (value["value"] as Value) : {},
  };
}

function intentOf(value: unknown): string {
  return JSON.stringify(value);
}

/** Minimal in-memory engine used to consume the shared compensation vectors. */
class CompensationVectorNetwork implements Network {
  private readonly promises = new Map<string, DurablePromise>();
  private readonly tasks = new Map<string, VectorTask>();
  private readonly records = new Map<string, CompensationRecord>();
  private readonly intents = new Map<string, string>();

  private fail(kind: string, status: number, data: unknown): never {
    const response: ResponseEnvelope<unknown> = {
      kind,
      head: { corrId: "vector", status, version: VERSION },
      data,
    };
    throw Object.assign(new Error(`vector status ${status}`), { response });
  }

  private ok<D>(kind: string, data: D): ResponseEnvelope<D> {
    return {
      kind,
      head: { corrId: "vector", status: 200, version: VERSION },
      data,
    };
  }

  private openRecord(id: string): CompensationRecord | undefined {
    const record = this.records.get(id);
    if (record === undefined) return undefined;
    if (record.outcome !== undefined || record.phase === "interrupted") {
      return undefined;
    }
    return record;
  }

  private requireLease(
    kind: string,
    id: string,
    pid: unknown,
    version: unknown,
  ): void {
    const task = this.tasks.get(id);
    if (task === undefined || task.state !== "acquired") {
      this.fail(kind, 409, { code: "not_acquired", message: "no lease" });
    }
    if (task.pid !== pid || task.version !== version) {
      this.fail(kind, 409, {
        code: "lease_holder_mismatch",
        message: "stale lease",
      });
    }
  }

  private settleRoot(record: CompensationRecord): void {
    if (
      record.outcome !== "completed" &&
      record.outcome !== "compensation_failed"
    ) {
      return;
    }
    const root = this.promises.get(record.id);
    if (root?.state !== "pending") return;
    root.state = "rejected";
    root.value = record.originalFailure.value;
    root.settledAt = record.terminalAt;
    record.rootState = "rejected";
    record.settledAt = record.terminalAt;
    const task = this.tasks.get(record.id);
    if (task) task.state = "fulfilled";
  }

  private recompute(
    record: CompensationRecord,
    allowedResolutions: readonly string[],
    now: number,
  ): void {
    const failed = record.actions.find((action) => action.state === "failed");
    const unknown = record.actions.find((action) => action.state === "unknown");
    const inProgress = record.actions.find(
      (action) => action.state === "in_progress",
    );
    const anyReport = record.actions.some(
      (action) => action.state !== "not_started",
    );
    const allCompleted =
      record.actions.length > 0 &&
      record.actions.every((action) => action.state === "completed");

    const open = (
      action: CompensationAction,
      resolutions: readonly string[],
    ): void => {
      if (record.intervention !== undefined) return;
      record.intervention = {
        actionId: action.actionId,
        failure: action.failure ?? {
          childId: action.targetChildId,
          value: {},
        },
        ...(action.evidence !== undefined ? { evidence: action.evidence } : {}),
        allowedResolutions:
          resolutions.length === 0 ? DEFAULT_RESOLUTIONS : [...resolutions],
        status: "open",
        openedAt: now,
        intentDigest: "",
      };
      record.interventions = [
        ...(record.interventions ?? []),
        record.intervention,
      ];
    };

    if (failed !== undefined) {
      open(failed, allowedResolutions);
      record.phase = "compensation_failed";
      record.outcome = "compensation_failed";
      record.terminalAt ??= now;
      record.blockingActionId = failed.actionId;
    } else if (unknown !== undefined) {
      open(unknown, allowedResolutions);
      record.phase = "needs_intervention";
      record.outcome = undefined;
      record.terminalAt = undefined;
      record.blockingActionId = unknown.actionId;
    } else if (allCompleted) {
      record.phase = "completed";
      record.outcome = "completed";
      record.terminalAt ??= now;
      record.blockingActionId = undefined;
    } else if (inProgress !== undefined) {
      record.phase = record.externalWaitId !== undefined ? "waiting" : "running";
      record.outcome = undefined;
      record.terminalAt = undefined;
      record.blockingActionId ??= inProgress.actionId;
    } else {
      record.phase = anyReport ? "running" : "declared";
      record.outcome = undefined;
      record.terminalAt = undefined;
    }
    record.updatedAt = now;
    this.settleRoot(record);
  }

  private begin(data: Record<string, unknown>): ResponseEnvelope<unknown> {
    const kind = "compensation.begin";
    const id = data["id"] as string;
    if (data["recordVersion"] !== 1) {
      this.fail(kind, 400, {
        code: "unsupported_compensation_version",
        message: "unsupported version",
      });
    }
    const rawActions = data["actions"];
    if (!Array.isArray(rawActions)) {
      this.fail(kind, 400, { code: "invalid_argument", message: "actions" });
    }
    const seen = new Set<string>();
    const actions: CompensationAction[] = [];
    for (let index = 0; index < rawActions.length; index++) {
      const raw = rawActions[index] as Record<string, unknown>;
      const actionId = raw["actionId"];
      const targetChildId = raw["targetChildId"];
      if (typeof actionId !== "string" || typeof targetChildId !== "string") {
        this.fail(kind, 400, { code: "invalid_argument", message: "action" });
      }
      if (actionId.length > 256 || targetChildId.length > 512) {
        this.fail(kind, 400, {
          code: "invalid_argument",
          message: "action bounds",
        });
      }
      if (seen.has(actionId)) {
        this.fail(kind, 400, {
          code: "invalid_compensation_plan",
          message: "duplicate action",
        });
      }
      seen.add(actionId);
      const order = raw["order"] === undefined
        ? rawActions.length - index - 1
        : raw["order"];
      const group = raw["group"];
      actions.push({
        actionId,
        targetChildId,
        compensationChildId: compensationChildId(id, actionId),
        declarationIndex: index,
        order: typeof order === "number" ? order : 0,
        ...(typeof group === "string" ? { group } : {}),
        state: "not_started",
        started: false,
        reports: [],
      });
    }
    const originalFailure = failureOf(data["originalFailure"]);
    const intent = intentOf({
      recordVersion: 1,
      originalFailure,
      actions: actions.map((action) => ({
        actionId: action.actionId,
        targetChildId: action.targetChildId,
        order: action.order,
        group: action.group ?? "",
      })),
    });
    const existing = this.records.get(id);
    if (existing !== undefined) {
      if (this.intents.get(id) !== intent) {
        this.fail(kind, 409, {
          code: "compensation_plan_conflict",
          message: "different plan",
          compensation: existing,
        });
      }
      return this.ok(kind, {
        compensation: existing,
        promise: this.promises.get(id),
        created: false,
      });
    }
    if (rawActions.length === 0) {
      this.fail(kind, 400, {
        code: "invalid_compensation_plan",
        message: "empty plan",
      });
    }
    if (this.promises.get(id)?.state !== "pending") {
      this.fail(kind, 409, {
        code: "run_not_pending",
        message: "not pending",
      });
    }
    this.requireLease(kind, id, data["pid"], data["version"]);
    const record: CompensationRecord = {
      version: 1,
      id,
      phase: "declared",
      originalFailure,
      actions,
      intentDigest: intent,
      createdAt: 1_700_000_000_000,
      updatedAt: 1_700_000_000_000,
      rootState: "pending",
      interventions: [],
    };
    this.records.set(id, record);
    this.intents.set(id, intent);
    return this.ok(kind, {
      compensation: record,
      promise: this.promises.get(id),
      created: true,
    });
  }

  private report(data: Record<string, unknown>): ResponseEnvelope<unknown> {
    const kind = "compensation.action_report";
    const id = data["id"] as string;
    const actionId = data["actionId"] as string;
    const record = this.records.get(id);
    if (record === undefined) {
      this.fail(kind, 404, { code: "not_found", message: "missing" });
    }
    const action = record.actions.find((entry) => entry.actionId === actionId);
    if (action === undefined) {
      this.fail(kind, 404, {
        code: "compensation_action_not_found",
        message: "missing action",
        compensation: record,
      });
    }
    const outcome = data["outcome"] as CompensationActionOutcome | undefined;
    if (action.outcome !== undefined) {
      if (action.outcome === outcome) {
        return this.ok(kind, {
          compensation: record,
          promise: this.promises.get(id),
        });
      }
      this.fail(kind, 409, {
        code: "compensation_action_outcome_conflict",
        message: "different outcome",
        compensation: record,
      });
    }
    if (record.outcome !== undefined || record.phase === "interrupted") {
      this.fail(kind, 409, {
        code: "compensation_closed",
        message: "closed",
        compensation: record,
      });
    }
    this.requireLease(kind, id, data["pid"], data["version"]);
    action.started = true;
    action.reportedAt = 1_700_000_000_001;
    if (outcome === undefined) {
      action.state = "in_progress";
      const externalWaitId = data["externalWaitId"];
      const waitReason = data["waitReason"];
      if (typeof externalWaitId === "string") {
        record.externalWaitId = externalWaitId;
      }
      if (typeof waitReason === "string") record.waitReason = waitReason;
      record.blockingActionId = actionId;
      record.phase = record.externalWaitId !== undefined ? "waiting" : "running";
      return this.ok(kind, {
        compensation: record,
        promise: this.promises.get(id),
      });
    }

    const failure = failureOf(data["failure"]);
    const evidence =
      typeof data["evidence"] === "string" ? data["evidence"] : undefined;
    action.state = outcome;
    action.outcome = outcome;
    action.failure = failure;
    action.evidence = evidence;
    action.reports = [
      ...action.reports,
      {
        outcome,
        failure,
        ...(evidence !== undefined ? { evidence } : {}),
        pid: String(data["pid"] ?? ""),
        version: Number(data["version"] ?? 0),
        reportedAt: 1_700_000_000_001,
      },
    ];
    record.blockingActionId = actionId;
    const allowed = Array.isArray(data["allowedResolutions"])
      ? data["allowedResolutions"].filter(
          (entry): entry is string => typeof entry === "string",
        )
      : [];
    if (allowed.length > 0) action.allowedResolutions = allowed;
    this.recompute(record, allowed, 1_700_000_000_001);
    return this.ok(kind, {
      compensation: record,
      promise: this.promises.get(id),
    });
  }

  private resolve(data: Record<string, unknown>): ResponseEnvelope<unknown> {
    const kind = "compensation.resolve";
    const id = data["id"] as string;
    const actionId = data["actionId"] as string;
    const resolution = data["resolution"] as string;
    const record = this.records.get(id);
    if (record === undefined) {
      this.fail(kind, 404, { code: "not_found", message: "missing" });
    }
    const intervention = record.intervention;
    if (intervention === undefined) {
      this.fail(kind, 409, {
        code: "intervention_conflict",
        message: "no intervention",
        compensation: record,
      });
    }
    if (intervention.status === "resolved") {
      if (intervention.resolution === resolution) {
        return this.ok(kind, {
          compensation: record,
          promise: this.promises.get(id),
        });
      }
      if (record.outcome !== undefined) {
        this.fail(kind, 409, {
          code: "compensation_closed",
          message: "terminal",
          compensation: record,
        });
      }
      this.fail(kind, 409, {
        code: "resolution_conflict",
        message: "already resolved",
        compensation: record,
      });
    }
    const terminalMarkAcknowledgement =
      record.outcome === "compensation_failed" &&
      record.phase !== "interrupted" &&
      (resolution === "mark_completed" || resolution === "mark_failed");
    if (
      !terminalMarkAcknowledgement &&
      !intervention.allowedResolutions.includes(resolution)
    ) {
      this.fail(kind, 400, {
        code: "invalid_resolution",
        message: "not allowed",
        compensation: record,
      });
    }
    const action = record.actions.find((entry) => entry.actionId === actionId);
    if (action === undefined) {
      this.fail(kind, 404, {
        code: "compensation_action_not_found",
        message: "missing action",
        compensation: record,
      });
    }
    const actionOutcome = data["actionOutcome"] as
      | CompensationActionOutcome
      | undefined;
    const terminalAcknowledgement =
      record.outcome !== undefined &&
      ((action.state === "failed" &&
        resolution === "mark_failed" &&
        (actionOutcome === undefined || actionOutcome === "failed")) ||
        (action.state === "unknown" && actionOutcome !== undefined));
    if (record.outcome !== undefined && !terminalAcknowledgement) {
      this.fail(kind, 409, {
        code: "compensation_closed",
        message: "terminal",
        compensation: record,
      });
    }
    if (
      actionOutcome !== undefined &&
      action.state !== "unknown" &&
      action.outcome !== actionOutcome
    ) {
      this.fail(kind, 409, {
        code: "resolution_conflict",
        message: "settled outcome",
        compensation: record,
      });
    }
    intervention.status = "resolved";
    intervention.resolution = resolution;
    intervention.resolutionEvidence =
      typeof data["evidence"] === "string" ? data["evidence"] : undefined;
    intervention.resolvedAt = 1_700_000_000_002;
    if (actionOutcome !== undefined && action.state === "unknown") {
      action.state = actionOutcome;
      action.outcome = actionOutcome;
      action.started = true;
      action.reports = [
        ...action.reports,
        {
          outcome: actionOutcome,
          failure: action.failure,
          pid: "",
          version: 0,
          reportedAt: 1_700_000_000_002,
        },
      ];
    }
    if (record.outcome === undefined) {
      this.recompute(record, [], 1_700_000_000_002);
    }
    return this.ok(kind, {
      compensation: record,
      promise: this.promises.get(id),
    });
  }

  async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    const data = env.data as Record<string, unknown>;
    const id = typeof data["id"] === "string" ? data["id"] : "";
    switch (env.kind) {
      case "promise.create": {
        const promise: DurablePromise = {
          id,
          state: "pending",
          param: (data["param"] as Value | undefined) ?? {},
          value: {},
          tags: (data["tags"] as Record<string, string> | undefined) ?? {},
          timeoutAt: Number(data["timeoutAt"] ?? 0),
          createdAt: 1_700_000_000_000,
        };
        this.promises.set(id, promise);
        return this.ok(env.kind, { promise }) as ResponseEnvelope<R>;
      }
      case "task.acquire": {
        const task = this.tasks.get(id) ?? {
          id,
          state: "pending",
          version: 0,
        };
        task.state = "acquired";
        task.version += 1;
        task.pid = data["pid"] as string;
        this.tasks.set(id, task);
        return this.ok(env.kind, {
          task,
          promise: this.promises.get(id),
        }) as ResponseEnvelope<R>;
      }
      case "task.release": {
        const task = this.tasks.get(id);
        if (task) {
          task.state = "pending";
          task.pid = undefined;
        }
        return this.ok(env.kind, {}) as ResponseEnvelope<R>;
      }
      case "task.fulfill": {
        const open = this.openRecord(id);
        if (open !== undefined) {
          this.fail(env.kind, 409, {
            code: "compensation_open",
            message: "open",
            compensation: open,
          });
        }
        const root = this.promises.get(id);
        if (root) root.state = "rejected";
        const task = this.tasks.get(id);
        if (task) task.state = "fulfilled";
        return this.ok(env.kind, { promise: root }) as ResponseEnvelope<R>;
      }
      case "compensation.begin":
        return this.begin(data) as ResponseEnvelope<R>;
      case "compensation.action_report":
        return this.report(data) as ResponseEnvelope<R>;
      case "compensation.resolve":
        return this.resolve(data) as ResponseEnvelope<R>;
      case "compensation.get": {
        const record = this.records.get(id);
        if (record === undefined) {
          this.fail(env.kind, 404, { code: "not_found", message: "missing" });
        }
        return this.ok(env.kind, {
          compensation: record,
          promise: this.promises.get(id),
        }) as ResponseEnvelope<R>;
      }
      case "cancel.request": {
        const record = this.records.get(id);
        const root = this.promises.get(id);
        if (record?.outcome !== undefined) {
          return this.ok(env.kind, {
            cancellation: { winner: "completed_before_cancel" },
            promise: root,
          }) as ResponseEnvelope<R>;
        }
        if (record !== undefined) {
          for (const action of record.actions) {
            if (action.state === "in_progress") {
              action.state = "unknown";
              action.outcome = "unknown";
              action.started = true;
            }
          }
          record.phase = "interrupted";
          record.outcome = "interrupted";
          record.terminalAt = 1_700_000_000_003;
        }
        if (root) {
          root.state = "rejected_canceled";
          root.settledAt = 1_700_000_000_003;
        }
        return this.ok(env.kind, {
          cancellation: { winner: "canceled" },
          promise: root,
        }) as ResponseEnvelope<R>;
      }
      case "run.inspect": {
        const record = this.records.get(id);
        const reason =
          record?.phase === "interrupted"
            ? {
                kind: "interrupted",
                action: "reconcile_effect",
                authority: "unknown",
              }
            : record?.outcome !== undefined
              ? record.phase === "compensation_failed" &&
                record.intervention?.status === "open"
                ? { kind: "needs_intervention", action: "resolve_intervention" }
                : { kind: "terminal" }
              : record?.phase === "waiting"
            ? {
                kind: "approval",
                action: "settle_approval",
                waitId: record.externalWaitId,
              }
            : record?.phase === "needs_intervention"
              ? { kind: "needs_intervention", action: "resolve_intervention" }
              : { kind: "unknown", action: "inspect_run", authority: "observed" };
        return this.ok(env.kind, {
          compensation: record,
          reason,
        }) as ResponseEnvelope<R>;
      }
      default:
        throw new Error(`unexpected vector kind ${env.kind}`);
    }
  }

  subscribe(): Promise<() => void> {
    return Promise.reject(new Error("not used"));
  }

  publish(): Promise<void> {
    return Promise.reject(new Error("not used"));
  }

  close(): Promise<void> {
    return Promise.resolve();
  }
}

function errorCode(error: unknown): string | undefined {
  const data = (error as { response?: ResponseEnvelope<unknown> }).response?.data;
  return isRecord(data) && typeof data["code"] === "string"
    ? data["code"]
    : undefined;
}

function responseData(error: unknown): Record<string, unknown> {
  const data = (error as { response?: ResponseEnvelope<unknown> }).response?.data;
  return isRecord(data) ? data : {};
}

const NETWORKS: ReadonlyArray<readonly [string, () => Network]> = [
  ["model", () => new CompensationVectorNetwork()],
  [
    "LocalNetwork",
    () => new LocalNetwork({ clock: new LocalClock(1_700_000_000_000) }),
  ],
];

// LocalNetwork does not implement run cancellation, so vectors that send
// cancel.request run against the model only.
const usesCancellation = (vector: (typeof vectors)[number]): boolean =>
  vector.steps.some((step) => step.kind === "cancel.request");

describe.each(NETWORKS)("compensation wire vectors against %s", (name, make) => {
  for (const vector of vectors) {
    it.skipIf(name === "LocalNetwork" && usesCancellation(vector))(vector.id, async () => {
      const network = make();
      for (const step of vector.steps) {
        const expected = step.expect;
        const expectedStatus = expected["status"] as number;
        try {
          const response = await network.send({
            kind: step.kind,
            head: { corrId: "", version: "" },
            data: step.data,
          });
          expect(response.head.status).toBe(200);
          expect(expectedStatus).toBe(200);
          const data = response.data as Record<string, unknown>;
          const record = data["compensation"] as CompensationRecord | undefined;
          const promise = data["promise"] as DurablePromise | undefined;
          if (expected["created"] !== undefined) {
            expect(data["created"]).toBe(expected["created"]);
          }
          if (expected["phase"] !== undefined) {
            expect(record?.phase).toBe(expected["phase"]);
          }
          if (expected["actionCount"] !== undefined) {
            expect(record?.actions.length).toBe(expected["actionCount"]);
          }
          if (expected["actionState"] !== undefined) {
            expect(record?.actions[0]?.state).toBe(expected["actionState"]);
          }
          if (expected["secondActionState"] !== undefined) {
            expect(record?.actions[1]?.state).toBe(expected["secondActionState"]);
          }
          if (expected["actionOutcome"] !== undefined) {
            expect(record?.actions[0]?.outcome).toBe(expected["actionOutcome"]);
          }
          if (expected["actionGroup"] !== undefined) {
            expect(record?.actions[0]?.group).toBe(expected["actionGroup"]);
          }
          if (expected["reservedPrefix"] !== undefined) {
            expect(
              record?.actions[0]?.compensationChildId.startsWith(
                expected["reservedPrefix"] as string,
              ),
            ).toBe(true);
          }
          if (expected["outcome"] !== undefined) {
            expect(record?.outcome).toBe(expected["outcome"]);
          }
          if (expected["outcomeAbsent"] === true) {
            expect(record?.outcome).toBeUndefined();
          }
          if (expected["rootState"] !== undefined) {
            expect(record?.rootState).toBe(expected["rootState"]);
          }
          if (expected["rootPromiseState"] !== undefined) {
            expect(promise?.state).toBe(expected["rootPromiseState"]);
          }
          if (expected["reportCount"] !== undefined) {
            expect(record?.actions[0]?.reports.length).toBe(
              expected["reportCount"],
            );
          }
          if (expected["interventionStatus"] !== undefined) {
            expect(record?.intervention?.status).toBe(
              expected["interventionStatus"],
            );
          }
          if (expected["interventionCount"] !== undefined) {
            expect(record?.interventions.length).toBe(
              expected["interventionCount"],
            );
          }
          if (expected["interventionAction"] !== undefined) {
            expect(record?.intervention?.actionId).toBe(
              expected["interventionAction"],
            );
          }
          if (expected["allowedResolutions"] !== undefined) {
            expect(record?.intervention?.allowedResolutions).toEqual(
              expected["allowedResolutions"],
            );
          }
          if (expected["resolution"] !== undefined) {
            expect(record?.intervention?.resolution).toBe(expected["resolution"]);
          }
          if (expected["blockingActionId"] !== undefined) {
            expect(record?.blockingActionId).toBe(expected["blockingActionId"]);
          }
          if (expected["externalWaitId"] !== undefined) {
            expect(record?.externalWaitId).toBe(expected["externalWaitId"]);
          }
          if (expected["reasonKind"] !== undefined) {
            expect(data["reason"]).toMatchObject({
              kind: expected["reasonKind"],
            });
          }
          if (expected["reasonWaitId"] !== undefined) {
            expect(data["reason"]).toMatchObject({
              waitId: expected["reasonWaitId"],
            });
          }
          if (expected["winner"] !== undefined) {
            expect(data["cancellation"]).toMatchObject({
              winner: expected["winner"],
            });
          }
        } catch (error) {
          if (error instanceof Error && error.name === "AssertionError") {
            throw error;
          }
          expect(expectedStatus).toBeGreaterThanOrEqual(400);
          const response = (
            error as { response?: ResponseEnvelope<unknown> }
          ).response;
          expect(response?.head.status).toBe(expectedStatus);
          if (expected["code"] !== undefined) {
            expect(errorCode(error)).toBe(expected["code"]);
          }
          if (expected["compensation"] !== undefined) {
            expect(responseData(error)["compensation"]).toBeDefined();
          }
        }
      }
    });
  }
});
