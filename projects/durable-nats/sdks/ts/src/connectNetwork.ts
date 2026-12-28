import {
  newCorrId,
  requestOrigin,
  NatsNetwork,
  type NatsNetworkResourceCounts,
} from "./network.js";
import type { Network, NetworkStatus } from "./network.js";
import {
  decodeRetryEnvelope,
  decodeTaskParking,
  decodeTaskRetryDecision,
  VERSION,
  type TaskRetryEnvelope,
} from "./wire.js";
import {
  KNOWN_ERROR_STATUSES,
  NetworkError,
  PayloadTooLargeError,
  UnrecognizedReplyError,
  isUnrecognizedReply,
  parseHttpBodyLimit,
  parseStatePayloadLimit,
  isSignalErrorCode,
  signalErrorCodeFromMessage,
  taskErrorDataFromMessage,
} from "./errors.js";
import { ENGINE_INFO_KIND } from "./engineDiscovery.js";
import {
  assertReplyKind,
  assertSuccessReplyData,
  isPromiseRecord,
  isRecord,
} from "./reply.js";
import type {
  RequestEnvelope,
  ResponseEnvelope,
  DurablePromise,
  Task,
} from "./wire.js";
import type { NetworkRequestOptions, NetworkSubscribeOptions } from "./network.js";
import {
  normalizeSignalReceipt,
  normalizeSignalReceiveData,
} from "./signals.js";
import {
  parseCancellationNotices,
  parseCancellationRecord,
} from "./cancellation.js";
import { parseCompensationRecord } from "./compensation.js";

interface NatsLifecycle {
  get(): Promise<NatsNetwork>;
  close(): Promise<void>;
}

/** Test-only snapshot of the Connect transport's process-side resources. */
export interface ConnectNetworkResourceCounts {
  readonly statusListeners: number;
  readonly httpRequests: number;
  readonly httpTimers: number;
  readonly nats: NatsNetworkResourceCounts | undefined;
}

function lazyNats(natsUrl: string, origin: string): NatsLifecycle {
  let pending: Promise<NatsNetwork> | undefined;
  return {
    get() {
      if (!pending) {
        pending = NatsNetwork.connect({ url: natsUrl }, origin).catch((err) => {
          pending = undefined;
          const cause = err instanceof Error ? err.message : String(err);
          return Promise.reject(
            new Error(`NATS connect to ${natsUrl} failed: ${cause}`),
          );
        });
      }
      return pending;
    },
    async close() {
      if (!pending) return;
      let nats: NatsNetwork;
      try {
        nats = await pending;
      } catch {
        return;
      }
      return nats.close();
    },
  };
}

const KNOWN_KINDS = new Set([
  "engine.info",
  "object.get",
  "object.commit",
  "object.invoke",
  "object.turn",
  "object.turn.commit",
  "promise.get",
  "promise.create",
  "promise.settle",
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

function normalizeValue(v: unknown): { headers?: Record<string, string>; data?: string } {
  if (!v || typeof v !== "object") return {};
  const val = v as { headers?: Record<string, string>; data?: string };
  const headers =
    val.headers && Object.keys(val.headers).length > 0 ? val.headers : undefined;
  const data = val.data !== "" ? val.data : undefined;
  if (headers === undefined && data === undefined) return {};
  return {
    ...(headers !== undefined ? { headers } : {}),
    ...(data !== undefined ? { data } : {}),
  };
}

function toNumber(v: unknown): number {
  if (typeof v === "number") return v;
  if (typeof v === "string" && v !== "") {
    const n = Number(v);
    if (!Number.isNaN(n)) return n;
  }
  return 0;
}

function toOptionalCounter(v: unknown): number | undefined {
  if (v === undefined || v === null) return undefined;
  const n = toNumber(v);
  return Number.isSafeInteger(n) && n >= 0 ? n : undefined;
}

// Protobuf JSON serializes uint64 as strings. Preserve invalid values for
// reply validation instead of turning malformed fields into valid defaults.
function protobufUint64(value: unknown): unknown {
  return typeof value === "string" && /^(0|[1-9][0-9]*)$/.test(value)
    ? Number(value)
    : value;
}

function normalizePromise(p: unknown): DurablePromise | undefined {
  if (!p || typeof p !== "object") return undefined;
  const raw = p as Record<string, unknown>;
  const settlementSeq = toOptionalCounter(raw["settlementSeq"]);
  return {
    id: raw["id"] as string,
    state: raw["state"] as DurablePromise["state"],
    param: normalizeValue(raw["param"]),
    value: normalizeValue(raw["value"]),
    tags: (raw["tags"] as Record<string, string>) ?? {},
    timeoutAt: toNumber(raw["timeoutAt"]),
    createdAt: toNumber(raw["createdAt"]),
    ...(raw["settledAt"] !== undefined ? { settledAt: toNumber(raw["settledAt"]) } : {}),
    ...(settlementSeq !== undefined ? { settlementSeq } : {}),
  };
}

function normalizeJournalChild(entry: unknown): DurablePromise | undefined {
  // Validate before normalization can turn a malformed value into an empty one.
  if (!isRecord(entry) || !isPromiseRecord({
    ...entry, timeoutAt: protobufUint64(entry["timeoutAt"]), createdAt: protobufUint64(entry["createdAt"]),
  })) throw new Error("invalid journal tail entry");
  return normalizePromise(entry);
}

function normalizeTask(t: unknown): Task | undefined {
  if (!t || typeof t !== "object") return undefined;
  const raw = t as Record<string, unknown>;
  const attempt = toOptionalCounter(raw["attempt"]);
  const retry: TaskRetryEnvelope = decodeRetryEnvelope(raw, { protoInt64: true });
  const parked = decodeTaskParking(raw["parked"], { protoInt64: true });
  return {
    id: raw["id"] as string,
    state: raw["state"] as string,
    version: typeof raw["version"] === "number" ? raw["version"] : 0,
    resumes: Array.isArray(raw["resumes"]) ? (raw["resumes"] as string[]) : [],
    ...(raw["ttl"] !== undefined ? { ttl: toNumber(raw["ttl"]) } : {}),
    ...(raw["pid"] !== undefined ? { pid: raw["pid"] as string } : {}),
    ...(attempt !== undefined ? { attempt } : {}),
    ...retry,
    ...(parked !== undefined ? { parked } : {}),
  };
}

function normalizePreload(p: unknown): DurablePromise[] {
  if (!Array.isArray(p)) return [];
  return p
    .map((item) => normalizePromise(item))
    .filter((x): x is DurablePromise => x !== undefined);
}

const CONNECT_CODE_TO_STATUS: Record<string, number> = {
  invalid_argument: 400,
  not_found: 404,
  already_exists: 409,
  failed_precondition: 422,
  permission_denied: 403,
  unimplemented: 501,
  unavailable: 503,
  internal: 500,
  unknown: 500,
  data_loss: 500,
};

/**
 * HTTP statuses for Connect errors carrying engine-specific details.
 */
const CONNECT_CODE_TO_HTTP: Record<string, number> = {
  canceled: 499,
  invalid_argument: 400,
  failed_precondition: 400,
  out_of_range: 400,
  unauthenticated: 401,
  permission_denied: 403,
  not_found: 404,
  already_exists: 409,
  aborted: 409,
  resource_exhausted: 429,
  internal: 500,
  unknown: 500,
  data_loss: 500,
  unimplemented: 501,
  unavailable: 503,
  deadline_exceeded: 504,
};

const SIGNAL_ERROR_STATUS: Record<string, number> = {
  conflict: 409,
  expired: 410,
  workflow_finished: 409,
  generation_closed: 409,
  inbox_full: 429,
};

const SIGNAL_ERROR_CONNECT_HTTP: Record<string, number> = {
  conflict: 409,
  expired: 400,
  workflow_finished: 409,
  generation_closed: 409,
  inbox_full: 429,
};

function isSignalKind(kind: string): boolean {
  return kind.startsWith("signal.");
}

const SIGNAL_ERROR_DETAIL_TYPE = "durable_nats.v1.SignalErrorDetail";
const GONE_ERROR_DETAIL_TYPE = "durable_nats.v1.GoneErrorDetail";

function detailedEngineStatus(
  kind: string,
  body: Record<string, unknown> | undefined,
  httpStatus: number,
): number | undefined {
  if (body === undefined) return undefined;
  if (!isSignalKind(kind)) {
    if (httpStatus !== 400 || body["code"] !== "failed_precondition") return undefined;
    const details = body["details"];
    const gone = Array.isArray(details) && details.some((entry) =>
      isRecord(entry) && entry["value"] === "" &&
      (entry["type"] === GONE_ERROR_DETAIL_TYPE ||
        entry["type"] === `type.googleapis.com/${GONE_ERROR_DETAIL_TYPE}`)
    );
    return gone ? 410 : undefined;
  }
  // Older signal engines included data.code only in the error message.
  const data = signalErrorDataForResponse(body, httpStatus);
  const dataCode = data?.["code"];
  const code = typeof dataCode === "string"
    ? dataCode
    : signalErrorCodeFromMessage(body["message"]);
  return code === undefined ? undefined : SIGNAL_ERROR_STATUS[code];
}

function signalErrorDataFromDetails(
  details: unknown,
): Record<string, unknown> | undefined {
  if (!Array.isArray(details)) return undefined;
  for (const entry of details) {
    if (!isRecord(entry)) continue;
    const type = entry["type"];
    if (
      type !== SIGNAL_ERROR_DETAIL_TYPE
      && type !== `type.googleapis.com/${SIGNAL_ERROR_DETAIL_TYPE}`
    ) {
      continue;
    }

    const debug = entry["debug"];
    if (
      isRecord(debug)
      && typeof debug["code"] === "string"
      && isSignalErrorCode(debug["code"])
    ) {
      return { ...debug };
    }

    const value = entry["value"];
    if (typeof value === "string") {
      const decoded = decodeSignalErrorDetail(value);
      if (decoded !== undefined) return decoded;
    }
  }
  return undefined;
}

function signalErrorDataForResponse(
  body: Record<string, unknown>,
  httpStatus: number,
): Record<string, unknown> | undefined {
  const data = signalErrorDataFromDetails(body["details"]);
  if (data === undefined) return undefined;
  const code = data["code"];
  if (typeof code !== "string") return undefined;
  return SIGNAL_ERROR_CONNECT_HTTP[code] === httpStatus ? data : undefined;
}

interface ProtoCursor {
  readonly bytes: Uint8Array;
  offset: number;
}

function protoVarint(cursor: ProtoCursor): number | undefined {
  let value = 0;
  let multiplier = 1;
  for (let index = 0; index < 10; index++) {
    if (cursor.offset >= cursor.bytes.length) return undefined;
    const byte = cursor.bytes[cursor.offset]!;
    cursor.offset++;
    if (index === 9 && byte > 1) return undefined;
    value += (byte & 0x7f) * multiplier;
    if (!Number.isSafeInteger(value)) return undefined;
    if ((byte & 0x80) === 0) return value;
    multiplier *= 128;
  }
  return undefined;
}

function protoBytes(cursor: ProtoCursor): Uint8Array | undefined {
  const length = protoVarint(cursor);
  if (length === undefined) return undefined;
  const end = cursor.offset + length;
  if (end > cursor.bytes.length) return undefined;
  const value = cursor.bytes.subarray(cursor.offset, end);
  cursor.offset = end;
  return value;
}

function protoString(cursor: ProtoCursor): string | undefined {
  const value = protoBytes(cursor);
  return value === undefined ? undefined : new TextDecoder().decode(value);
}

function protoField(cursor: ProtoCursor): { field: number; wire: number } | undefined {
  const tag = protoVarint(cursor);
  if (tag === undefined) return undefined;
  const field = Math.floor(tag / 8);
  if (field === 0) return undefined;
  return { field, wire: tag & 0x07 };
}

function protoSkip(cursor: ProtoCursor, wire: number): boolean {
  if (wire === 0) return protoVarint(cursor) !== undefined;
  if (wire === 1) {
    if (cursor.offset + 8 > cursor.bytes.length) return false;
    cursor.offset += 8;
    return true;
  }
  if (wire === 2) return protoBytes(cursor) !== undefined;
  if (wire === 5) {
    if (cursor.offset + 4 > cursor.bytes.length) return false;
    cursor.offset += 4;
    return true;
  }
  return false;
}

function decodeSignalReceipt(bytes: Uint8Array): Record<string, unknown> | undefined {
  const cursor: ProtoCursor = { bytes, offset: 0 };
  let inbox: string | undefined;
  let signal: string | undefined;
  let messageId: string | undefined;
  let sequence: number | undefined;
  let state: string | undefined;
  let payloadHash: string | undefined;
  let timeoutAt: number | undefined;
  let acceptedAt: number | undefined;
  let deliveredAt: number | undefined;
  let deliveryCount: number | undefined;
  let generation: number | undefined;

  while (cursor.offset < cursor.bytes.length) {
    const field = protoField(cursor);
    if (field === undefined) return undefined;
    if (field.field === 1 && field.wire === 2) {
      inbox = protoString(cursor);
    } else if (field.field === 2 && field.wire === 2) {
      signal = protoString(cursor);
    } else if (field.field === 3 && field.wire === 2) {
      messageId = protoString(cursor);
    } else if (field.field === 4 && field.wire === 0) {
      sequence = protoVarint(cursor);
    } else if (field.field === 5 && field.wire === 2) {
      state = protoString(cursor);
    } else if (field.field === 6 && field.wire === 2) {
      payloadHash = protoString(cursor);
    } else if (field.field === 7 && field.wire === 0) {
      timeoutAt = protoVarint(cursor);
    } else if (field.field === 8 && field.wire === 0) {
      acceptedAt = protoVarint(cursor);
    } else if (field.field === 9 && field.wire === 0) {
      deliveredAt = protoVarint(cursor);
    } else if (field.field === 10 && field.wire === 0) {
      deliveryCount = protoVarint(cursor);
    } else if (field.field === 11 && field.wire === 0) {
      generation = protoVarint(cursor);
    } else if (!protoSkip(cursor, field.wire)) {
      return undefined;
    }
    if (
      (field.field === 1 && inbox === undefined)
      || (field.field === 2 && signal === undefined)
      || (field.field === 3 && messageId === undefined)
      || (field.field === 4 && sequence === undefined)
      || (field.field === 5 && state === undefined)
      || (field.field === 6 && payloadHash === undefined)
      || (field.field === 7 && timeoutAt === undefined)
      || (field.field === 8 && acceptedAt === undefined)
      || (field.field === 9 && deliveredAt === undefined)
      || (field.field === 10 && deliveryCount === undefined)
      || (field.field === 11 && generation === undefined)
    ) {
      return undefined;
    }
  }

  if (
    inbox === undefined
    || signal === undefined
    || messageId === undefined
    || state === undefined
    || payloadHash === undefined
  ) {
    return undefined;
  }

  const receipt: Record<string, unknown> = {
    inbox,
    signal,
    messageId,
    sequence: sequence ?? 0,
    state,
    payloadHash,
    acceptedAt: acceptedAt ?? 0,
    deliveryCount: deliveryCount ?? 0,
    generation: generation ?? 0,
  };
  if (timeoutAt !== undefined) receipt["timeoutAt"] = timeoutAt;
  if (deliveredAt !== undefined) receipt["deliveredAt"] = deliveredAt;
  return receipt;
}

function decodeSignalErrorDetail(value: string): Record<string, unknown> | undefined {
  let bytes: Uint8Array;
  try {
    bytes = new Uint8Array(Buffer.from(value, "base64"));
  } catch {
    return undefined;
  }

  const cursor: ProtoCursor = { bytes, offset: 0 };
  let code: string | undefined;
  let message: string | undefined;
  let receipt: Record<string, unknown> | undefined;
  let retryable: boolean | undefined;
  let activeGeneration: number | undefined;
  let taskId: string | undefined;

  while (cursor.offset < cursor.bytes.length) {
    const field = protoField(cursor);
    if (field === undefined) return undefined;
    if (field.field === 1 && field.wire === 2) {
      code = protoString(cursor);
    } else if (field.field === 2 && field.wire === 2) {
      message = protoString(cursor);
    } else if (field.field === 3 && field.wire === 2) {
      const value = protoBytes(cursor);
      if (value === undefined) return undefined;
      receipt = decodeSignalReceipt(value);
    } else if (field.field === 4 && field.wire === 0) {
      const value = protoVarint(cursor);
      if (value === undefined) return undefined;
      retryable = value !== 0;
    } else if (field.field === 5 && field.wire === 0) {
      activeGeneration = protoVarint(cursor);
    } else if (field.field === 6 && field.wire === 2) {
      taskId = protoString(cursor);
    } else if (!protoSkip(cursor, field.wire)) {
      return undefined;
    }
    if (
      (field.field === 1 && code === undefined)
      || (field.field === 2 && message === undefined)
      || (field.field === 5 && activeGeneration === undefined)
      || (field.field === 6 && taskId === undefined)
    ) {
      return undefined;
    }
  }

  if (code === undefined || !isSignalErrorCode(code)) return undefined;
  const data: Record<string, unknown> = { code };
  if (message !== undefined) data["message"] = message;
  if (receipt !== undefined) data["receipt"] = receipt;
  if (retryable !== undefined) data["retryable"] = retryable;
  if (activeGeneration !== undefined) data["activeGeneration"] = activeGeneration;
  if (taskId !== undefined && taskId !== "") data["taskId"] = taskId;
  return data;
}

const DEFAULT_REQUEST_TIMEOUT_MS = 30_000;
export const DEFAULT_HTTP_BODY_LIMIT_BYTES = 4 * 1024 * 1024;

const te = new TextEncoder();

function connectCodeToStatus(code: string | undefined): number {
  if (code === undefined) return 500;
  return CONNECT_CODE_TO_STATUS[code] ?? 500;
}

function responseStatus(kind: string, code: string | undefined, httpStatus: number): number {
  if (code !== undefined) {
    const mapped = CONNECT_CODE_TO_STATUS[code];
    if (mapped !== undefined) return mapped;
  }
  return kind === ENGINE_INFO_KIND ? httpStatus : 500;
}

export function buildHttpBody(origin: string, kind: string, data: unknown): unknown {
  const d = data as Record<string, unknown>;

  switch (kind) {
    case "object.get":
      return { origin, name: d["name"], key: d["key"], commandId: d["commandId"] };

    case "object.invoke":
      return { ...d, origin };

    case "object.turn":
      return {
        origin, name: d["name"], key: d["key"], action: d["action"],
        leaseMs: d["leaseMs"], turnToken: d["turnToken"], waiterId: d["waiterId"],
      };

    case "object.turn.commit":
    case "object.commit":
      return {
        ...(kind === "object.turn.commit" && { turnToken: d["turnToken"] }),
        origin,
        name: d["name"],
        key: d["key"],
        expectedVersion: d["expectedVersion"],
        state: d["state"],
        commandId: d["commandId"],
        fingerprint: d["fingerprint"],
        result: d["result"],
      };

    case "promise.get":
      return {
        origin,
        id: d["id"],
        ...(d["journalLimit"] !== undefined ? { journalLimit: d["journalLimit"] } : {}),
      };

    case "promise.create":
      return {
        origin,
        id: d["id"],
        timeoutAt: d["timeoutAt"],
        param: d["param"],
        tags: d["tags"],
      };

    case "promise.settle":
      return { origin, id: d["id"], state: d["state"], value: d["value"] };

    case "promise.register_callback":
      return { origin, awaiter: d["awaiter"], awaited: d["awaited"] };

    case "promise.register_listener":
      return { origin, awaited: d["awaited"], address: d["address"] };

    case "task.get":
      return { origin, id: d["id"] };

    case "task.create": {
      const action = d["action"] as Record<string, unknown>;
      const actionData = action["data"] as Record<string, unknown>;
      return {
        origin,
        pid: d["pid"],
        ttl: d["ttl"],
        action: {
          promiseId: actionData["id"],
          promiseTimeoutAt: actionData["timeoutAt"],
          promiseParam: actionData["param"],
          promiseTags: actionData["tags"],
        },
      };
    }

    case "task.acquire": {
      const declaration = d["declaration"];
      return {
        origin,
        id: d["id"],
        version: d["version"],
        pid: d["pid"],
        ttl: d["ttl"],
        ...(declaration !== undefined ? { declaration } : {}),
      };
    }

    case "task.release": {
      const retry = decodeTaskRetryDecision(d["retry"]);
      return {
        origin,
        id: d["id"],
        version: d["version"],
        ...(retry !== undefined ? { retry } : {}),
      };
    }

    case "task.heartbeat":
      return { origin, pid: d["pid"], tasks: d["tasks"] };

    case "task.fulfill": {
      const action = d["action"] as Record<string, unknown>;
      const actionData = action["data"] as Record<string, unknown>;
      return {
        origin,
        id: d["id"],
        version: d["version"],
        action: {
          promiseState: actionData["state"],
          promiseValue: actionData["value"],
        },
      };
    }

    case "task.suspend": {
      const rawActions = d["actions"] as Array<unknown>;
      return {
        origin,
        id: d["id"],
        version: d["version"],
        callbacks: rawActions.map((a) => {
          const parsed: Record<string, unknown> =
            typeof a === "string" ? (JSON.parse(a) as Record<string, unknown>) : (a as Record<string, unknown>);
          const ad = parsed["data"] as Record<string, unknown>;
          return { awaiter: ad["awaiter"], awaited: ad["awaited"] };
        }),
      };
    }

    case "task.fence": {
      const action = d["action"] as Record<string, unknown>;
      const actionKind = action["kind"] as string;
      const actionData = action["data"] as Record<string, unknown>;
      let httpAction: Record<string, unknown>;
      if (actionKind === "promise.create") {
        httpAction = {
          kind: "TASK_FENCE_KIND_PROMISE_CREATE",
          promiseId: actionData["id"],
          promiseTimeoutAt: actionData["timeoutAt"],
          promiseParam: actionData["param"],
          promiseTags: actionData["tags"],
        };
      } else {
        httpAction = {
          kind: "TASK_FENCE_KIND_PROMISE_SETTLE",
          promiseId: actionData["id"],
          promiseState: actionData["state"],
          promiseValue: actionData["value"],
        };
      }
      return { origin, id: d["id"], version: d["version"], action: httpAction };
    }

    case "task.halt":
      return { origin, id: d["id"] };

    case "task.continue":
      return { origin, id: d["id"] };

    case "worker.announce": {
      const declaration = d["declaration"];
      return {
        origin,
        group: d["group"],
        ...(declaration !== undefined ? { declaration } : {}),
      };
    }

    case "schedule.get":
      return { origin, id: d["id"] };

    case "schedule.create":
      return {
        origin,
        id: d["id"],
        cron: d["cron"],
        promiseId: d["promiseId"],
        promiseTimeout: d["promiseTimeout"],
        promiseParam: d["promiseParam"],
        promiseTags: d["promiseTags"],
      };

    case "schedule.delete":
      return { origin, id: d["id"] };

    case "signal.send":
      return {
        origin,
        inbox: d["inbox"],
        signal: d["signal"],
        messageId: d["messageId"],
        payload: d["payload"],
        timeoutAt: d["timeoutAt"],
        generation: d["generation"],
        inboxCapacity: d["inboxCapacity"],
        signalCapacity: d["signalCapacity"],
      };

    case "signal.receive":
      return {
        origin,
        inbox: d["inbox"],
        signal: d["signal"],
        taskId: d["taskId"],
        version: d["version"],
        generation: d["generation"],
        cursor: d["cursor"],
        wait: d["wait"],
      };

    case "signal.bind":
      return {
        origin,
        inbox: d["inbox"],
        generation: d["generation"],
        taskId: d["taskId"],
      };

    case "signal.receipt":
      return {
        origin,
        inbox: d["inbox"],
        signal: d["signal"],
        messageId: d["messageId"],
      };

    case "signal.close":
      return { origin, inbox: d["inbox"] };

    case "cancel.request":
      return {
        origin,
        id: d["id"],
        cancelId: d["cancelId"],
        reason: d["reason"],
        ...(d["requester"] !== undefined ? { requester: d["requester"] } : {}),
      };

    case "cancel.get":
      return { origin, id: d["id"] };

    case "cancel.ack":
      return {
        origin,
        id: d["id"],
        pid: d["pid"],
        version: d["version"],
        effect: d["effect"],
        cleanup: d["cleanup"],
      };

    case "cancel.reconcile":
      return {
        origin,
        id: d["id"],
        outcome: d["outcome"],
        evidence: d["evidence"],
      };

    case "compensation.begin":
      return {
        origin,
        id: d["id"],
        pid: d["pid"],
        version: d["version"],
        recordVersion: d["recordVersion"],
        originalFailure: d["originalFailure"],
        actions: d["actions"],
      };

    case "compensation.action_report":
      return {
        origin,
        id: d["id"],
        pid: d["pid"],
        version: d["version"],
        actionId: d["actionId"],
        ...(d["outcome"] !== undefined ? { outcome: d["outcome"] } : {}),
        ...(d["failure"] !== undefined ? { failure: d["failure"] } : {}),
        ...(d["evidence"] !== undefined ? { evidence: d["evidence"] } : {}),
        ...(d["externalWaitId"] !== undefined
          ? { externalWaitId: d["externalWaitId"] }
          : {}),
        ...(d["waitReason"] !== undefined ? { waitReason: d["waitReason"] } : {}),
        ...(d["allowedResolutions"] !== undefined
          ? { allowedResolutions: d["allowedResolutions"] }
          : {}),
      };

    case "compensation.intervention_open":
      return {
        origin,
        id: d["id"],
        pid: d["pid"],
        version: d["version"],
        actionId: d["actionId"],
        failure: d["failure"],
        ...(d["evidence"] !== undefined ? { evidence: d["evidence"] } : {}),
        ...(d["allowedResolutions"] !== undefined
          ? { allowedResolutions: d["allowedResolutions"] }
          : {}),
        ...(d["externalWaitId"] !== undefined
          ? { externalWaitId: d["externalWaitId"] }
          : {}),
      };

    case "compensation.resolve":
      return {
        origin,
        id: d["id"],
        actionId: d["actionId"],
        resolution: d["resolution"],
        ...(d["evidence"] !== undefined ? { evidence: d["evidence"] } : {}),
        ...(d["actionOutcome"] !== undefined
          ? { actionOutcome: d["actionOutcome"] }
          : {}),
      };

    case "compensation.get":
      return { origin, id: d["id"] };

    default:
      return { origin, ...d };
  }
}

export function kindToEndpoint(kind: string): string {
  const compensationMethods: Record<string, string> = {
    "compensation.begin": "Begin",
    "compensation.action_report": "ReportAction",
    "compensation.intervention_open": "OpenIntervention",
    "compensation.resolve": "Resolve",
    "compensation.get": "Get",
  };
  const compensationMethod = compensationMethods[kind];
  if (compensationMethod !== undefined) {
    return `CompensationService/${compensationMethod}`;
  }
  if (kind === "object.turn.commit") return "ObjectService/CommitObjectTurn";
  const parts = kind.split(".");
  const service = parts[0]!;
  const method = parts
    .slice(1)
    .map((p) =>
      p
        .split("_")
        .map((w) => w[0]!.toUpperCase() + w.slice(1))
        .join(""),
    )
    .join("");
  const serviceMap: Record<string, string> = {
    engine: "EngineService",
    object: "ObjectService",
    promise: "PromiseService",
    task: "TaskService",
    schedule: "ScheduleService",
    worker: "WorkerService",
    signal: "SignalService",
    cancel: "CancelService",
    compensation: "CompensationService",
  };
  if (service === "object") {
    const objectMethod =
      kind === "object.invoke"
        ? "InvokeObject"
        : kind === "object.get"
          ? "GetObject"
          : kind === "object.commit"
            ? "CommitObject"
            : kind === "object.turn"
              ? "TurnObject"
              : method;
    return `${serviceMap.object}/${objectMethod}`;
  }
  return `${serviceMap[service] ?? service}/${method}`;
}

export function buildResponseData(
  kind: string,
  corrId: string,
  requestActionKind: string | undefined,
  body: Record<string, unknown>,
): unknown {
  switch (kind) {
    case "object.invoke":
      // Protobuf JSON omits empty repeated fields.
      if (body["status"] === "inspected") return { entries: [], ...body };
      if (requestActionKind === "readsteering") return { instructions: [], ...body };
      return body;
    case "object.turn":
      return body;
    case "object.get":
    case "object.turn.commit":
    case "object.commit": {
      const receipt = body["receipt"];
      return {
        ...body,
        version: protobufUint64(body["version"]),
        ...(isRecord(receipt)
          ? { receipt: { ...receipt, version: protobufUint64(receipt["version"]) } }
          : {}),
      };
    }

    case "promise.get": {
      const data = { promise: normalizePromise(body["promise"]) };
      const journalTail = body["journalTail"];
      if (journalTail !== undefined && !Array.isArray(journalTail)) throw new Error("invalid journal tail");
      return {
        ...data,
        ...(journalTail !== undefined ? { journalTail: journalTail.map(normalizeJournalChild) } : {}),
        ...(typeof body["journalComplete"] === "boolean"
          ? { journalComplete: body["journalComplete"] }
          : {}),
      };
    }
    case "promise.create":
    case "promise.settle":
    case "promise.register_callback":
    case "promise.register_listener":
      return { promise: normalizePromise(body["promise"]) };

    case "promise.search": {
      const promises = Array.isArray(body["promises"]) ? body["promises"] : [];
      const cursor = body["cursor"];
      return {
        promises: promises.map(normalizePromise).filter((p): p is DurablePromise => p !== undefined),
        ...(typeof cursor === "string" && cursor !== "" ? { cursor } : {}),
        ...(typeof body["inventoryToken"] === "string" ? { inventoryToken: body["inventoryToken"] } : {}),
        ...(body["inventoryRevision"] !== undefined
          ? { inventoryRevision: toNumber(body["inventoryRevision"]) }
          : {}),
        ...(body["inventoryCount"] !== undefined
          ? { inventoryCount: toNumber(body["inventoryCount"]) }
          : {}),
        ...(typeof body["inventoryComplete"] === "boolean" ? { inventoryComplete: body["inventoryComplete"] } : {}),
      };
    }

    case "task.get":
      return { task: normalizeTask(body["task"]) };

    case "task.create":
    case "task.acquire":
      return {
        task: normalizeTask(body["task"]),
        promise: normalizePromise(body["promise"]),
        preload: normalizePreload(body["preload"]),
      };

    case "task.suspend":
      return body["status"] === 300
        ? { preload: normalizePreload(body["preload"]) }
        : {};

    case "task.fulfill":
      return { promise: normalizePromise(body["promise"]) };

    case "task.fence":
      return {
        action: {
          kind: requestActionKind ?? "",
          head: {
            corrId,
            status: toNumber(body["actionStatus"]),
            version: VERSION,
          },
          data: { promise: normalizePromise(body["actionPromise"]) },
        },
        preload: normalizePreload(body["preload"]),
      };

    case "task.release":
    case "task.halt":
    case "task.continue":
      return {};

    case "task.heartbeat":
      return {
        status: toNumber(body["status"]),
        cancellations: parseCancellationNotices(body["cancellations"]),
      };

    case "cancel.request":
      return {
        cancellation: parseCancellationRecord(body["cancellation"]),
        promise: normalizePromise(body["promise"]),
        created: body["created"] === true,
      };

    case "cancel.get":
    case "cancel.ack":
    case "cancel.reconcile":
      return {
        cancellation: parseCancellationRecord(body["cancellation"]),
        promise: normalizePromise(body["promise"]),
      };

    case "compensation.begin":
      return {
        compensation: parseCompensationRecord(body["compensation"]),
        promise: normalizePromise(body["promise"]),
        created: body["created"] === true,
      };

    case "compensation.action_report":
    case "compensation.intervention_open":
    case "compensation.resolve":
    case "compensation.get":
      return {
        compensation: parseCompensationRecord(body["compensation"]),
        promise: normalizePromise(body["promise"]),
      };

    case "run.inspect":
      return {
        ...body,
        ...(isRecord(body["compensation"])
          ? { compensation: parseCompensationRecord(body["compensation"]) }
          : {}),
      };

    case "schedule.get":
    case "schedule.create": {
      const s = body["schedule"] as Record<string, unknown> | undefined;
      if (!s) return { schedule: undefined };
      return {
        schedule: {
          id: s["id"],
          cron: s["cron"],
          promiseId: s["promiseId"],
          promiseTimeout: toNumber(s["promiseTimeout"]),
          promiseParam: s["promiseParam"] ?? {},
          promiseTags: (s["promiseTags"] as Record<string, string>) ?? {},
          createdAt: toNumber(s["createdAt"]),
          nextRunAt: toNumber(s["nextRunAt"]),
          ...(s["lastRunAt"] !== undefined ? { lastRunAt: toNumber(s["lastRunAt"]) } : {}),
        },
      };
    }

    case "schedule.delete":
      return {};

    case "signal.send":
      return {
        receipt: normalizeSignalReceipt(body["receipt"]),
        duplicate: body["duplicate"] === true,
        activeGeneration: toNumber(body["activeGeneration"]),
      };

    case "signal.receive":
      return normalizeSignalReceiveData(body);

    case "signal.bind":
      return {
        inbox: typeof body["inbox"] === "string" ? body["inbox"] : "",
        activeGeneration: toNumber(body["activeGeneration"]),
        taskId: typeof body["taskId"] === "string" ? body["taskId"] : "",
      };

    case "signal.receipt":
      return {
        receipt: normalizeSignalReceipt(body["receipt"]),
        activeGeneration: toNumber(body["activeGeneration"]),
      };

    case "signal.close":
      return {
        inbox: typeof body["inbox"] === "string" ? body["inbox"] : "",
        state: typeof body["state"] === "string" ? body["state"] : "",
      };

    default:
      return body;
  }
}

export function reconstructResponse(
  kind: string,
  corrId: string,
  httpStatus: number,
  body: Record<string, unknown>,
  requestActionKind?: string,
): ResponseEnvelope<unknown> {
  if (httpStatus !== 200) {
    const code = body["code"] as string | undefined;
    const message = body["message"] as string | undefined;
    const status = detailedEngineStatus(kind, body, httpStatus)
      ?? responseStatus(kind, code, httpStatus);
    const signalData = isSignalKind(kind)
      ? signalErrorDataForResponse(body, httpStatus)
      : undefined;
    return {
      kind,
      head: { corrId, status, version: VERSION },
      data: signalData ?? taskErrorDataFromMessage(kind, status, message) ?? message ?? "http error",
    };
  }

  const inlineStatus =
    typeof body["status"] === "number" && body["status"] !== 0 ? body["status"] : 200;

  const data = buildResponseData(kind, corrId, requestActionKind, body);

  return {
    kind,
    head: { corrId, status: inlineStatus, version: VERSION },
    data,
  };
}

export class ConnectNetwork implements Network {
  private readonly getNats: () => Promise<NatsNetwork>;
  private readonly closeNats: () => Promise<void>;
  private readonly natsLabel: string;
  private readonly httpUrl: string;
  private readonly origin: string;
  private readonly requestTimeoutMs: number;
  private readonly httpBodyLimitBytes: number;
  private readonly statusListeners = new Set<(status: NetworkStatus) => void>();
  private statusAttached = false;
  private natsStatusUnsubscribe: (() => void) | undefined;
  private natsResource: NatsNetwork | undefined;
  private httpRequests = 0;
  private httpTimers = 0;

  constructor(
    innerOrUrl: NatsNetwork | string,
    httpUrl: string,
    origin: string,
    requestTimeoutMs = DEFAULT_REQUEST_TIMEOUT_MS,
    httpBodyLimitBytes = DEFAULT_HTTP_BODY_LIMIT_BYTES,
  ) {
    this.httpUrl = httpUrl;
    this.origin = origin;
    if (!Number.isFinite(requestTimeoutMs) || requestTimeoutMs <= 0) {
      throw new RangeError("requestTimeoutMs must be a positive finite number");
    }
    if (Number.isNaN(httpBodyLimitBytes)) {
      throw new RangeError("httpBodyLimitBytes must be non-negative or Infinity");
    }
    if (httpBodyLimitBytes < 0) {
      throw new RangeError("httpBodyLimitBytes must be non-negative or Infinity");
    }
    this.requestTimeoutMs = requestTimeoutMs;
    this.httpBodyLimitBytes = httpBodyLimitBytes;
    if (typeof innerOrUrl === "string") {
      this.natsLabel = innerOrUrl;
      const nats = lazyNats(innerOrUrl, origin);
      this.getNats = nats.get;
      this.closeNats = nats.close;
    } else {
      this.natsLabel = "(pre-connected)";
      const fixed = innerOrUrl;
      this.getNats = () => Promise.resolve(fixed);
      this.closeNats = () => fixed.close();
      this.trackNats(fixed);
    }
  }

  private trackNats(nats: NatsNetwork): NatsNetwork {
    this.natsResource = nats;
    if (this.statusAttached) return nats;
    if (!nats || typeof nats.onStatus !== "function") return nats;
    this.statusAttached = true;
    this.natsStatusUnsubscribe = nats.onStatus((status) => {
      for (const listener of [...this.statusListeners]) {
        try {
          listener(status);
        } catch {
          // A readiness listener must not break the transport status loop.
        }
      }
    });
    return nats;
  }

  onStatus(listener: (status: NetworkStatus) => void): () => void {
    this.statusListeners.add(listener);
    void this.getNats().then(
      (nats) => this.trackNats(nats),
      () => undefined,
    );
    return () => {
      this.statusListeners.delete(listener);
    };
  }

  async send<D, R>(
    env: RequestEnvelope<D>,
    options: NetworkRequestOptions = {},
  ): Promise<ResponseEnvelope<R>> {
    if (options.signal?.aborted) throw abortReason(options.signal);

    const origin = requestOrigin(options, this.origin);
    const corrId = newCorrId();
    const stamped: RequestEnvelope<D> = {
      ...env,
      head: {
        ...env.head,
        corrId,
        version: VERSION,
        "workflow:origin": origin,
      },
    };

    if (stamped.kind.startsWith("debug.") || !KNOWN_KINDS.has(stamped.kind)) {
      let nats: NatsNetwork;
      try {
        nats = await this.getNats();
      } catch (err) {
        const e = err instanceof Error ? err : new Error(String(err));
        throw new NetworkError(`NATS unavailable (${this.natsLabel}): ${e.message}`, err);
      }
      return this.trackNats(nats).send<D, R>(stamped, options);
    }

    const endpoint = kindToEndpoint(stamped.kind);
    const url = `${this.httpUrl}/durable_nats.v1.${endpoint}`;
    const httpBody = buildHttpBody(origin, stamped.kind, stamped.data);
    const bodyText = JSON.stringify(httpBody);
    const bodyBytes = te.encode(bodyText).length;
    if (bodyBytes > this.httpBodyLimitBytes) {
      throw new PayloadTooLargeError({
        operation: stamped.kind,
        size: bodyBytes,
        limit: this.httpBodyLimitBytes,
        kind: "transport",
      });
    }

    const requestActionKind = stamped.kind === "object.invoke"
      ? (stamped.data as { action: string }).action
      : stamped.kind === "task.fence"
        ? (
            (stamped.data as Record<string, unknown>)["action"] as Record<string, unknown>
          )["kind"] as string | undefined
        : undefined;

    const controller = new AbortController();
    let timedOut = false;
    let removeAbortListener: (() => void) | undefined;
    const callerSignal = options.signal;
    if (callerSignal) {
      const onAbort = (): void => controller.abort(callerSignal.reason);
      callerSignal.addEventListener("abort", onAbort, { once: true });
      removeAbortListener = () => callerSignal.removeEventListener("abort", onAbort);
    }
    this.httpRequests++;
    const timer = setTimeout(() => {
      timedOut = true;
      controller.abort();
    }, this.requestTimeoutMs);
    this.httpTimers++;
    try {
      const res = await fetch(url, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: bodyText,
        signal: controller.signal,
      });

      if (!res.ok) {
        if (stamped.kind !== ENGINE_INFO_KIND && !KNOWN_ERROR_STATUSES.has(res.status)) {
          throw new UnrecognizedReplyError({
            transport: "http",
            reason: "status",
            status: res.status,
            kind: stamped.kind,
          });
        }

        let errBody: unknown;
        try {
          errBody = await res.json();
        } catch (err) {
          if (timedOut) throw err;
          throw new UnrecognizedReplyError({
            transport: "http",
            reason: "malformed_body",
            status: res.status,
            kind: stamped.kind,
            cause: err,
          });
        }
        if (!isRecord(errBody)) {
          throw new UnrecognizedReplyError({
            transport: "http",
            reason: "malformed_body",
            status: res.status,
            kind: stamped.kind,
            data: errBody,
          });
        }
        if (errBody["message"] !== undefined && typeof errBody["message"] !== "string") {
          throw new UnrecognizedReplyError({
            transport: "http",
            reason: "malformed_body",
            status: res.status,
            kind: stamped.kind,
            data: errBody,
          });
        }
        assertReplyKind(stamped.kind, errBody["kind"], res.status, "http");

        const code = typeof errBody["code"] === "string" ? errBody["code"] : undefined;
        const message = typeof errBody["message"] === "string" ? errBody["message"] : undefined;

        if (res.status === 429 && code === "resource_exhausted") {
          const limit = parseHttpBodyLimit(message);
          if (limit !== undefined) {
            throw new PayloadTooLargeError({
              operation: stamped.kind,
              size: bodyBytes,
              limit,
              kind: "transport",
            });
          }
        }

        if (res.status === 400 && code === "invalid_argument") {
          const parsed = parseStatePayloadLimit(message);
          if (parsed !== undefined) {
            throw new PayloadTooLargeError({
              operation: stamped.kind,
              size: parsed.size,
              limit: parsed.limit,
              kind: "state",
            });
          }
        }

        if (stamped.kind === ENGINE_INFO_KIND) {
          const status = responseStatus(stamped.kind, code, res.status);
          const resp: ResponseEnvelope<string> = {
            kind: stamped.kind,
            head: { corrId: stamped.head.corrId, status, version: VERSION },
            data: message ?? "http error",
          };
          throw Object.assign(new Error(`server error: status ${status}`), { response: resp });
        }

        if (code === undefined) {
          throw new UnrecognizedReplyError({
            transport: "http",
            reason: "code",
            status: res.status,
            kind: stamped.kind,
            data: errBody,
          });
        }
        const engineStatus = detailedEngineStatus(stamped.kind, errBody, res.status);
        const rawSignalData = isSignalKind(stamped.kind)
          ? signalErrorDataFromDetails(errBody["details"])
          : undefined;
        const signalData = isSignalKind(stamped.kind)
          ? signalErrorDataForResponse(errBody, res.status)
          : undefined;
        if (rawSignalData !== undefined && signalData === undefined) {
          throw new UnrecognizedReplyError({
            transport: "http",
            reason: "status",
            status: res.status,
            kind: stamped.kind,
            code,
            data: errBody,
          });
        }
        const mapped = CONNECT_CODE_TO_STATUS[code];
        if (engineStatus !== undefined) {
          const expectedHttp = CONNECT_CODE_TO_HTTP[code];
          if (expectedHttp !== res.status) {
            throw new UnrecognizedReplyError({
              transport: "http",
              reason: expectedHttp === undefined ? "code" : "status",
              status: res.status,
              kind: stamped.kind,
              code,
              data: errBody,
            });
          }
        } else {
          if (mapped === undefined) {
            throw new UnrecognizedReplyError({
              transport: "http",
              reason: "code",
              status: res.status,
              kind: stamped.kind,
              code,
              data: errBody,
            });
          }
          if (mapped !== res.status) {
            throw new UnrecognizedReplyError({
              transport: "http",
              reason: "status",
              status: res.status,
              kind: stamped.kind,
              code,
              data: errBody,
            });
          }
        }
        const status = engineStatus ?? mapped!;
        const resp: ResponseEnvelope<unknown> = {
          kind: stamped.kind,
          head: { corrId: stamped.head.corrId, status, version: VERSION },
          data: signalData ?? taskErrorDataFromMessage(stamped.kind, status, message) ?? message ?? "http error",
        };
        throw Object.assign(new Error(`server error: status ${status}`), { response: resp });
      }

      const httpStatus = typeof res.status === "number" ? res.status : 200;
      if (httpStatus !== 200) {
        throw new UnrecognizedReplyError({
          transport: "http",
          reason: "status",
          status: httpStatus,
          kind: stamped.kind,
        });
      }

      let body: unknown;
      try {
        body = await res.json();
      } catch (err) {
        if (timedOut) throw err;
        throw new UnrecognizedReplyError({
          transport: "http",
          reason: "malformed_body",
          status: httpStatus,
          kind: stamped.kind,
          cause: err,
        });
      }
      if (!isRecord(body)) {
        throw new UnrecognizedReplyError({
          transport: "http",
          reason: "malformed_body",
          status: httpStatus,
          kind: stamped.kind,
          data: body,
        });
      }
      if (body["kind"] !== undefined) {
        assertReplyKind(stamped.kind, body["kind"], 200, "http");
      }

      const status =
        typeof body["status"] === "number" && body["status"] !== 0
          ? (body["status"] as number)
          : 200;
      if (status !== 200 && !(stamped.kind === "task.suspend" && status === 300)) {
        throw new UnrecognizedReplyError({
          transport: "http",
          reason: "status",
          status,
          kind: stamped.kind,
          replyKind: typeof body["kind"] === "string" ? body["kind"] : undefined,
          data: body,
        });
      }

      let data: R;
      try {
        data = buildResponseData(
          stamped.kind,
          stamped.head.corrId,
          requestActionKind,
          body,
        ) as R;
      } catch (err) {
        if (isUnrecognizedReply(err)) throw err;
        throw new UnrecognizedReplyError({
          transport: "http",
          reason: "malformed_body",
          status,
          kind: stamped.kind,
          data: body,
          cause: err,
        });
      }
      assertSuccessReplyData(stamped.kind, status, data, "http", body);

      return {
        kind: stamped.kind,
        head: { corrId: stamped.head.corrId, status, version: VERSION },
        data,
      };
    } catch (err) {
      if (callerSignal?.aborted) {
        throw abortReason(callerSignal);
      }
      if (timedOut) {
        throw new NetworkError(
          `HTTP request to ${url} timed out after ${this.requestTimeoutMs} ms`,
          err,
        );
      }
      if (isUnrecognizedReply(err)) {
        throw err;
      }
      if (err instanceof PayloadTooLargeError) {
        throw err;
      }
      if (err instanceof NetworkError || (typeof err === "object" && err !== null && "response" in err)) {
        throw err;
      }
      throw new NetworkError(`HTTP request to ${url} failed`, err);
    } finally {
      clearTimeout(timer);
      this.httpTimers--;
      this.httpRequests--;
      removeAbortListener?.();
    }
  }

  async sendViaNats<D, R>(
    env: RequestEnvelope<D>,
    options: NetworkRequestOptions = {},
  ): Promise<ResponseEnvelope<R>> {
    let nats: NatsNetwork;
    try {
      nats = await this.getNats();
    } catch (err) {
      const e = err instanceof Error ? err : new Error(String(err));
      throw new NetworkError(`NATS unavailable (${this.natsLabel}): ${e.message}`, err);
    }
    return this.trackNats(nats).send<D, R>(env, options);
  }

  async subscribe(
    subject: string,
    cb: (raw: Uint8Array) => void,
    options: NetworkSubscribeOptions = {},
  ): Promise<() => void> {
    let nats: NatsNetwork;
    try {
      nats = await this.getNats();
    } catch (err) {
      const e = err instanceof Error ? err : new Error(String(err));
      throw new NetworkError(`NATS unavailable (${this.natsLabel}): ${e.message}`, err);
    }
    return this.trackNats(nats).subscribe(subject, cb, options);
  }

  async publish(subject: string, data: Uint8Array): Promise<void> {
    let nats: NatsNetwork;
    try {
      nats = await this.getNats();
    } catch (err) {
      const e = err instanceof Error ? err : new Error(String(err));
      throw new NetworkError(`NATS unavailable (${this.natsLabel}): ${e.message}`, err);
    }
    return this.trackNats(nats).publish(subject, data);
  }

  async close(): Promise<void> {
    this.natsStatusUnsubscribe?.();
    this.natsStatusUnsubscribe = undefined;
    this.statusListeners.clear();
    await this.closeNats();
  }

  /** @internal Counts for resource-bound tests; not part of the supported API. */
  resourceCountsForTest(): ConnectNetworkResourceCounts {
    return {
      statusListeners: this.statusListeners.size,
      httpRequests: this.httpRequests,
      httpTimers: this.httpTimers,
      nats: this.natsResource?.resourceCountsForTest(),
    };
  }
}

function abortReason(signal: AbortSignal): unknown {
  if (signal.reason !== undefined) return signal.reason;
  const error = new Error("HTTP request cancelled by caller");
  error.name = "AbortError";
  return error;
}
