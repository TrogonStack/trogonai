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
import { decodeRetryEnvelope, decodeTaskParking } from "./wire.js";

/** Reply kinds the engine contract defines. */
export const KNOWN_OPERATION_KINDS: ReadonlySet<string> = new Set([
  "engine.info",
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

function isPromiseRecord(value: unknown): boolean {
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
    case "promise.get":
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
