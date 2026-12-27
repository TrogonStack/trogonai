/**
 * Validation for replies received from the engine.
 *
 * A reply this SDK revision does not recognize must never be treated as
 * success, as an infrastructure failure, or as a known application status.
 * The worker relies on that distinction before it runs user code or settles
 * a durable promise.
 */

import {
  UnrecognizedReplyError,
  type UnrecognizedReplyReason,
} from "./errors.js";
import { decodeRetryEnvelope, decodeTaskParking, JOURNAL_LIMIT } from "./wire.js";

/** Reply kinds the engine contract defines. */
export const KNOWN_OPERATION_KINDS: ReadonlySet<string> = new Set([
  "engine.info",
  "object.get",
  "object.commit",
  "object.invoke",
  "object.turn",
  "object.turn.commit",
  "promise.get",
  "promise.create",
  "promise.settle",
  "promise.search",
  "promise.register_callback",
  "promise.register_listener",
  "task.get",
  "task.create",
  "task.acquire",
  "task.release",
  "task.heartbeat",
  "task.fulfill",
  "task.suspend",
  "task.fence",
  "task.halt",
  "task.continue",
  "worker.announce",
  "schedule.get",
  "schedule.create",
  "schedule.delete",
  "signal.send",
  "signal.receive",
  "signal.bind",
  "signal.receipt",
  "signal.close",
  "run.inspect",
  "cancel.request",
  "cancel.get",
  "cancel.ack",
  "cancel.reconcile",
  "compensation.begin",
  "compensation.action_report",
  "compensation.intervention_open",
  "compensation.resolve",
  "compensation.get",
]);

export function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isObjectValue(value: unknown): boolean {
  if (!isRecord(value)) return false;
  const { data, headers } = value;
  return (data === undefined || typeof data === "string") &&
    (headers === undefined || (isRecord(headers) && Object.values(headers).every(h => typeof h === "string")));
}

function uint(value: unknown, min = 0, max = 0xffffffff): value is number {
  return typeof value === "number" && Number.isInteger(value) && value >= min && value <= max;
}

function actorId(v: unknown): v is string {
  return typeof v === "string" && v.length > 0 && !v.includes("\0");
}

function actorFields(data: Record<string, unknown>): data is Record<string, unknown> & { sequence: number } {
  const { child, waitId } = data;
  return [data.invocationId, data.method].every(actorId) &&
    typeof data.status === "string" && ["queued", "running", "suspended", "succeeded", "failed", "cancelled"].includes(data.status) &&
    uint(data.sequence, 1) && uint(data.maxAttempts, 1, 100) &&
    uint(data.attempt, data.status === "running" ? 1 : 0, data.maxAttempts) &&
    uint(data.checkpointIndex) &&
    (waitId === undefined || (data.status === "suspended" && actorId(waitId))) &&
    (child === undefined || (data.status === "suspended" && waitId === undefined && isRecord(child) &&
      Object.keys(child).length === 3 && [child.name, child.key, child.invocationId].every(actorId)));
}

const inspectionFields = new Set([
  "invocationId", "method", "sequence", "status", "attempt", "maxAttempts", "checkpointIndex",
  "waitId", "child", "pendingInstructions", "leaseExpirations",
]);

export function isActorReply(data: unknown): boolean {
  if (!isRecord(data)) return false;
  if (data.status === "idle") return Object.keys(data).length === 1;
  if (!actorId(data.name) || !actorId(data.key)) return false;
  if (data.status === "inspected") {
    return Array.isArray(data.entries) && data.entries.length <= 100 &&
      data.entries.every((entry, i, entries) => isRecord(entry) && actorFields(entry) &&
        Object.keys(entry).every(key => inspectionFields.has(key)) &&
        uint(entry.pendingInstructions, 0, 100) && uint(entry.leaseExpirations) &&
        (i === 0 || entries[i - 1].sequence < entry.sequence)) &&
      (data.nextSequence === undefined || (uint(data.nextSequence, 1) && data.nextSequence === data.entries.at(-1)?.sequence));
  }
  const payload = (v: unknown) => isRecord(v) && isObjectValue(v) && actorId(v.data);
  return actorFields(data) && payload(data.input) &&
    (data.checkpointIndex === 0 ? data.progress === undefined : payload(data.progress)) &&
    (data.status === "succeeded" ? payload(data.result) : data.result === undefined) &&
    (data.instructions === undefined || (data.status === "running" && Array.isArray(data.instructions) && data.instructions.length <= 100 &&
      data.instructions.every((item, i, items) => isRecord(item) && uint(item.sequence, 1) &&
        (i === 0 || items[i - 1].sequence + 1 === item.sequence) && actorId(item.instructionId) && payload(item.instruction)))) &&
    (data.steering === undefined || payload(data.steering)) &&
    (data.resumeValue === undefined || payload(data.resumeValue)) &&
    (data.turnToken === undefined ? data.state === undefined :
      data.status === "running" && actorId(data.turnToken) && (data.state === undefined || payload(data.state)));
}

function isObjectResponse(kind: string, data: Record<string, unknown>): boolean {
  const { version, state, receipt, committed, duplicate } = data;
  if (typeof version !== "number" || !Number.isSafeInteger(version) || version < 0) return false;
  if (receipt !== undefined) {
    if (!isRecord(receipt) ||
      typeof receipt.version !== "number" || !Number.isSafeInteger(receipt.version) ||
      receipt.version < 1 || receipt.version > version ||
      typeof receipt.fingerprint !== "string" || !/^[0-9a-f]{64}$/.test(receipt.fingerprint) ||
      (receipt.result !== undefined && !isObjectValue(receipt.result))
    ) return false;
  }
  if (kind === "object.get") return version === 0 ? state === undefined : isObjectValue(state);
  if (typeof committed !== "boolean" || typeof duplicate !== "boolean") return false;
  if (!committed) return !duplicate && receipt === undefined;
  if (version === 0 || (duplicate && receipt === undefined)) return false;
  return receipt === undefined || receipt.version === version;
}

export function isPromiseRecord(value: unknown): boolean {
  if (!isRecord(value)) return false;
  if (typeof value["id"] !== "string" || typeof value["state"] !== "string") return false;
  if (value["param"] !== undefined && value["param"] !== null && !isRecord(value["param"])) {
    return false;
  }
  if (value["value"] !== undefined && value["value"] !== null && !isRecord(value["value"])) {
    return false;
  }
  if (value["tags"] !== undefined && value["tags"] !== null && !isRecord(value["tags"])) {
    return false;
  }
  if (
    value["timeoutAt"] !== undefined &&
    value["timeoutAt"] !== null &&
    typeof value["timeoutAt"] !== "number"
  ) {
    return false;
  }
  if (
    value["createdAt"] !== undefined &&
    value["createdAt"] !== null &&
    typeof value["createdAt"] !== "number"
  ) {
    return false;
  }
  return true;
}

function isTaskRecord(value: unknown): boolean {
  if (!isRecord(value)) return false;
  if (typeof value["id"] !== "string" || typeof value["state"] !== "string") return false;
  if (typeof value["version"] !== "number") return false;
  if (
    value["resumes"] !== undefined &&
    value["resumes"] !== null &&
    !Array.isArray(value["resumes"])
  ) {
    return false;
  }
  try {
    decodeRetryEnvelope(value);
    decodeTaskParking(value["parked"]);
  } catch {
    return false;
  }
  return true;
}

function isCancellationRecord(value: unknown): boolean {
  if (!isRecord(value)) return false;
  if (typeof value["id"] !== "string") return false;
  if (typeof value["cancelId"] !== "string") return false;
  if (typeof value["rootId"] !== "string") return false;
  if (typeof value["rootCancelId"] !== "string") return false;
  if (typeof value["stage"] !== "string") return false;
  if (typeof value["winner"] !== "string") return false;
  if (!isRecord(value["reason"])) return false;
  return isRecord(value["effect"]);
}

interface ReplyFailure {
  transport: "nats" | "http";
  requestKind: string;
  status: number | undefined;
  reason: UnrecognizedReplyReason;
  replyKind?: string | undefined;
  code?: string | undefined;
  data?: unknown;
  cause?: unknown;
}

function reject(failure: ReplyFailure): never {
  throw new UnrecognizedReplyError({
    transport: failure.transport,
    reason: failure.reason,
    status: failure.status,
    kind: failure.requestKind,
    replyKind: failure.replyKind,
    code: failure.code,
    data: failure.data,
    cause: failure.cause,
  });
}

/**
 * Checks the operation named by a reply. Error envelopes may have an empty
 * kind because the engine rejects the request before parsing it.
 */
export function assertReplyKind(
  requestKind: string,
  replyKind: unknown,
  status: number,
  transport: "nats" | "http",
): void {
  const kind = typeof replyKind === "string" ? replyKind : "";
  if (kind === requestKind) return;
  if (kind === "" && status >= 400) return;

  const reason: UnrecognizedReplyReason =
    kind !== "" && KNOWN_OPERATION_KINDS.has(kind) ? "operation" : "kind";
  reject({ transport, requestKind, status, reason, replyKind: kind });
}

function isStructuredErrorData(value: unknown): boolean {
  if (!isRecord(value)) return false;
  return typeof value["code"] === "string";
}

/** Error reply data is the engine's diagnostic string or structured error. */
export function assertErrorReplyData(
  requestKind: string,
  status: number,
  data: unknown,
  transport: "nats" | "http",
): void {
  if (typeof data === "string") return;
  // A 409 conflict is the one legacy error shape that existing clients and
  // tests carry as an empty object.
  if (status === 409 && isRecord(data)) return;
  // Newer engine refusals carry a structured code, for example
  // invalid_function_version, so the caller can correct the request.
  if (isStructuredErrorData(data)) return;
  reject({ transport, requestKind, status, reason: "malformed_body", data });
}

function requirePromise(
  requestKind: string,
  status: number,
  data: Record<string, unknown>,
  transport: "nats" | "http",
): void {
  if (isPromiseRecord(data["promise"])) return;
  reject({ transport, requestKind, status, reason: "malformed_body", data });
}

function requireTask(
  requestKind: string,
  status: number,
  data: Record<string, unknown>,
  transport: "nats" | "http",
): void {
  if (isTaskRecord(data["task"])) return;
  reject({ transport, requestKind, status, reason: "malformed_body", data });
}

function requirePreload(
  requestKind: string,
  status: number,
  data: Record<string, unknown>,
  transport: "nats" | "http",
): void {
  const preload = data["preload"];
  if (preload === undefined || preload === null) return;
  if (Array.isArray(preload) && preload.every(isPromiseRecord)) return;
  reject({ transport, requestKind, status, reason: "malformed_body", data });
}

/**
 * Validates the payload of a successful reply. `data` is the SDK-normalized
 * payload; `raw` is the transport body before normalization.
 */
export function assertSuccessReplyData(
  requestKind: string,
  status: number,
  data: unknown,
  transport: "nats" | "http",
  raw: unknown = data,
): void {
  if (transport === "nats" && requestKind === "debug.tick") {
    if (Array.isArray(data) && data.length === 0) return;
    reject({ transport, requestKind, status, reason: "malformed_body", data });
  }
  if (!isRecord(data)) {
    reject({ transport, requestKind, status, reason: "malformed_body", data });
  }
  if (
    isRecord(raw) &&
    raw["preload"] !== undefined &&
    raw["preload"] !== null &&
    !Array.isArray(raw["preload"])
  ) {
    reject({ transport, requestKind, status, reason: "malformed_body", data: raw });
  }

  switch (requestKind) {
    case "object.invoke":
      if (!isActorReply(data)) reject({ transport, requestKind, status, reason: "malformed_body", data });
      return;
    case "object.turn":
      if (typeof data.granted !== "boolean" ||
        (data.position !== undefined && (data.granted || typeof data.position !== "number" ||
          !Number.isInteger(data.position) || data.position < 1 || data.position > 0xffffffff)) ||
        (data.turnToken !== undefined && (!data.granted || typeof data.turnToken !== "string" || !data.turnToken))) {
        reject({ transport, requestKind, status, reason: "malformed_body", data });
      }
      return;
    case "object.turn.commit":
    case "object.get":
    case "object.commit":
      if (!isObjectResponse(requestKind, data)) {
        reject({ transport, requestKind, status, reason: "malformed_body", data });
      }
      return;

    case "promise.get": {
      requirePromise(requestKind, status, data, transport);
      const tail = data["journalTail"];
      if (tail !== undefined && (!Array.isArray(tail) || tail.length >= JOURNAL_LIMIT || !tail.every(isPromiseRecord))) {
        reject({ transport, requestKind, status, reason: "malformed_body", data });
      }
      return;
    }
    case "promise.create":
    case "promise.settle":
    case "promise.register_callback":
    case "promise.register_listener":
      requirePromise(requestKind, status, data, transport);
      return;

    case "promise.search":
      if (!Array.isArray(data["promises"])) {
        reject({ transport, requestKind, status, reason: "malformed_body", data });
      }
      return;

    case "task.get":
      requireTask(requestKind, status, data, transport);
      return;

    case "task.create":
    case "task.acquire":
      requireTask(requestKind, status, data, transport);
      requirePromise(requestKind, status, data, transport);
      requirePreload(requestKind, status, data, transport);
      return;

    case "task.fulfill":
      requirePromise(requestKind, status, data, transport);
      return;

    case "task.suspend":
      requirePreload(requestKind, status, data, transport);
      return;

    case "task.fence": {
      if (transport === "http") {
        const rawBody = isRecord(raw) ? raw : data;
        if (typeof rawBody["actionStatus"] !== "number") {
          reject({ transport, requestKind, status, reason: "malformed_body", data });
        }
        const actionPromise = rawBody["actionPromise"];
        if (actionPromise !== undefined && actionPromise !== null && !isPromiseRecord(actionPromise)) {
          reject({ transport, requestKind, status, reason: "malformed_body", data });
        }
      } else {
        const action = data["action"];
        if (!isRecord(action) || typeof action["kind"] !== "string") {
          reject({ transport, requestKind, status, reason: "malformed_body", data });
        }
      }
      requirePreload(requestKind, status, data, transport);
      return;
    }

    case "schedule.get":
    case "schedule.create":
      if (!isRecord(data["schedule"])) {
        reject({ transport, requestKind, status, reason: "malformed_body", data });
      }
      return;

    case "signal.send":
    case "signal.receipt":
      if (!isRecord(data["receipt"])) {
        reject({ transport, requestKind, status, reason: "malformed_body", data });
      }
      return;

    case "signal.receive":
      if (data["message"] !== null && !isRecord(data["message"])) {
        reject({ transport, requestKind, status, reason: "malformed_body", data });
      }
      return;

    case "signal.bind":
    case "signal.close":
      if (typeof data["inbox"] !== "string") {
        reject({ transport, requestKind, status, reason: "malformed_body", data });
      }
      return;

    case "task.heartbeat": {
      const cancellations = data["cancellations"];
      if (cancellations === undefined || cancellations === null) return;
      if (!Array.isArray(cancellations)) {
        reject({ transport, requestKind, status, reason: "malformed_body", data });
      }
      for (const notice of cancellations) {
        if (!isRecord(notice) || typeof notice["id"] !== "string") {
          reject({ transport, requestKind, status, reason: "malformed_body", data });
        }
      }
      return;
    }

    case "cancel.request":
    case "cancel.get":
    case "cancel.ack":
    case "cancel.reconcile":
      if (!isCancellationRecord(data["cancellation"])) {
        reject({ transport, requestKind, status, reason: "malformed_body", data });
      }
      requirePromise(requestKind, status, data, transport);
      return;

    case "compensation.begin":
    case "compensation.action_report":
    case "compensation.intervention_open":
    case "compensation.resolve":
    case "compensation.get":
      if (!isRecord(data["compensation"])) {
        reject({ transport, requestKind, status, reason: "malformed_body", data });
      }
      requirePromise(requestKind, status, data, transport);
      return;

    default:
      return;
  }
}
