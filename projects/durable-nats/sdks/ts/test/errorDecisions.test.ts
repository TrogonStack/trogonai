import { afterEach, describe, expect, it, vi } from "vitest";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import type { NatsConnection } from "@nats-io/transport-node";
import {
  ConnectNetwork,
  Constant,
  Context,
  FunctionRegistry,
  LocalNetwork,
  NatsNetwork,
  NetworkError,
  PromiseNamespace,
  UnrecognizedReplyError,
  ValueDecodeError,
  Worker,
  defaultCodec,
  runCoroutine,
} from "../src/index.js";
import {
  CancellationError,
  VERSION_MISMATCH_CODE,
  isInfrastructureError,
  isUnrecognizedReply,
  signalErrorCode,
  statusOf,
} from "../src/errors.js";
import type { Network, NetworkRequestOptions } from "../src/network.js";
import { VERSION } from "../src/wire.js";
import type {
  DurablePromise,
  RequestEnvelope,
  ResponseEnvelope,
  Value,
} from "../src/wire.js";
import type { Effect as CoroutineEffect } from "../src/coroutine.js";

const FIXTURE_ENV = "DURABLE_ERROR_DECISIONS_FIXTURE";
const FIXTURE_PATH = join(
  dirname(fileURLToPath(import.meta.url)),
  "../../../conformance/errors/decisions.json",
);

interface NatsSpec {
  kind?: string;
  corrId?: string;
  status?: number;
  status_header?: number;
  description?: string;
  data_shape?: string;
  payload_shape?: string;
  reply?: string;
  reason?: string;
  data_reason?: string;
}

interface HttpSpec {
  status: number | null;
  code: string | null;
  body_shape?: string;
  error?: string;
  reply?: string;
  reason?: string;
  message_prefix?: string;
}

interface FixtureEntry {
  id: string;
  condition: string;
  operation: string;
  nats: NatsSpec | null;
  http: HttpSpec | null;
  mutation_may_have_applied: boolean;
  safe_action: string;
  irreversible_effect_authorized: boolean;
  evidence: string;
  recognized?: boolean;
  ambiguous?: boolean;
  sdk_errors: Record<string, string>;
  notes: string;
}

interface Fixture {
  format_version: string;
  entries: FixtureEntry[];
}

function loadFixture(): Fixture {
  const path = process.env[FIXTURE_ENV] || FIXTURE_PATH;
  let text: string;
  try {
    text = readFileSync(path, "utf8");
  } catch (error) {
    throw new Error(`error decision fixture is missing or unreadable: ${path}: ${String(error)}`);
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch (error) {
    throw new Error(`error decision fixture is invalid JSON: ${path}: ${String(error)}`);
  }
  if (
    typeof parsed !== "object" ||
    parsed === null ||
    !Array.isArray((parsed as Fixture).entries)
  ) {
    throw new Error(`error decision fixture has no entries list: ${path}`);
  }
  return parsed as Fixture;
}

const FIXTURE = loadFixture();
const ENTRIES = new Map(FIXTURE.entries.map((entry) => [entry.id, entry]));

const te = new TextEncoder();
const HEAD = { corrId: "", version: "" };

type Transport = "nats" | "http";

type Observed =
  | {
      outcome: "error";
      status: number;
      infrastructure: boolean;
      signalCode: string | undefined;
      reason: string | undefined;
    }
  | {
      outcome: "unrecognized";
      status: number | undefined;
      code: string | undefined;
      reason: string;
      replyKind: string | undefined;
      signalCode: string | undefined;
    }
  | { outcome: "network"; retryable: boolean; timeout: boolean }
  | { outcome: "decode_error" }
  | { outcome: "ok"; followUp: "continues" | "reconciles" }
  | { outcome: "unexpected"; name: string; message: string };

function expectedStatus(
  status: number,
  signalCode?: string,
  reason?: string,
): Observed {
  return {
    outcome: "error",
    status,
    infrastructure: status === 0 || status === 408 || status === 429 || status >= 500,
    signalCode,
    reason,
  };
}

function expectedUnrecognized(
  status: number | undefined,
  reason: string,
  code?: string,
  replyKind?: string,
  signalCode?: string,
): Observed {
  return { outcome: "unrecognized", status, reason, code, replyKind, signalCode };
}

function expectedNetwork(retryable: boolean, timeout: boolean): Observed {
  return { outcome: "network", retryable, timeout };
}

const EXPECTATIONS: Record<string, { nats?: Observed; http?: Observed }> = {
  malformed_input_request: {
    nats: expectedStatus(400),
    http: expectedStatus(400),
  },
  malformed_input_envelope: {
    nats: expectedStatus(400),
    http: expectedStatus(400),
  },
  quota_state_payload_limit: {
    nats: expectedStatus(400),
    http: expectedStatus(400),
  },
  unavailable_engine_nats_no_responder: {
    nats: expectedNetwork(true, false),
  },
  unavailable_engine_http_connect: {
    http: expectedNetwork(true, false),
  },
  unavailable_engine_http_503: {
    http: expectedStatus(503),
  },
  missing_evidence_promise_get: {
    nats: expectedStatus(404),
    http: expectedStatus(404),
  },
  missing_evidence_task_acquire: {
    nats: expectedStatus(404),
    http: expectedStatus(404),
  },
  lease_conflict_task_acquire_version_mismatch: {
    nats: expectedStatus(409, undefined, VERSION_MISMATCH_CODE),
    http: expectedStatus(409, undefined, VERSION_MISMATCH_CODE),
  },
  malformed_input_function_version: {
    nats: expectedStatus(400),
    http: expectedStatus(400),
  },
  lease_conflict_fulfill: {
    nats: expectedStatus(409),
    http: expectedStatus(409),
  },
  lease_conflict_suspend: {
    nats: expectedStatus(409),
    http: expectedStatus(409),
  },
  lease_conflict_heartbeat: {
    nats: { outcome: "ok", followUp: "continues" },
    http: { outcome: "ok", followUp: "continues" },
  },
  corrupt_payload_value_decode: {
    nats: { outcome: "decode_error" },
    http: { outcome: "decode_error" },
  },
  unknown_future_error: {
    nats: expectedUnrecognized(418, "status", undefined, "promise.get"),
    http: expectedUnrecognized(400, "code", "future_code"),
  },
  local_wait_timeout: {
    nats: expectedNetwork(true, true),
    http: expectedNetwork(true, true),
  },
  // Signal kinds map to SignalService over Connect. Both transports expose
  // the engine status; HTTP carries data.code in the Connect error message.
  signal_inbox_full: {
    nats: expectedStatus(429, "inbox_full"),
    http: expectedStatus(429, "inbox_full"),
  },
  signal_send_conflict: {
    nats: expectedStatus(409, "conflict"),
    http: expectedStatus(409, "conflict"),
  },
  signal_send_expired: {
    nats: expectedStatus(410, "expired"),
    http: expectedStatus(410, "expired"),
  },
  signal_send_workflow_finished: {
    nats: expectedStatus(409, "workflow_finished"),
    http: expectedStatus(409, "workflow_finished"),
  },
  signal_send_generation_closed: {
    nats: expectedStatus(409, "generation_closed"),
    http: expectedStatus(409, "generation_closed"),
  },
  signal_receipt_missing: {
    nats: expectedStatus(404),
    http: expectedStatus(404),
  },
  signal_bind_conflict: {
    nats: expectedStatus(409, "conflict"),
    http: expectedStatus(409, "conflict"),
  },
  signal_bind_generation_closed: {
    nats: expectedStatus(409, "generation_closed"),
    http: expectedStatus(409, "generation_closed"),
  },
  signal_bind_workflow_finished: {
    nats: expectedStatus(409, "workflow_finished"),
    http: expectedStatus(409, "workflow_finished"),
  },
  cancel_request_not_found: {
    nats: expectedStatus(404, "not_found"),
    http: expectedStatus(404, "not_found"),
  },
  cancel_get_not_found: {
    nats: expectedStatus(404, "not_found"),
    http: expectedStatus(404, "not_found"),
  },
  cancel_ack_not_found: {
    nats: expectedStatus(404, "not_found"),
    http: expectedStatus(404, "not_found"),
  },
  cancel_reconcile_not_found: {
    nats: expectedStatus(404, "not_found"),
    http: expectedStatus(404, "not_found"),
  },
  cancel_request_intent_conflict: {
    nats: expectedStatus(409, "cancel_id_conflict"),
    http: expectedStatus(409, "cancel_id_conflict"),
  },
  cancel_request_unsupported_reason_version: {
    nats: expectedStatus(400, "unsupported_reason_version"),
    http: expectedStatus(400, "unsupported_reason_version"),
  },
  cancel_ack_not_acquired: {
    nats: expectedStatus(409, "not_acquired"),
    http: expectedStatus(409, "not_acquired"),
  },
  cancel_ack_lease_holder_mismatch: {
    nats: expectedStatus(409, "lease_holder_mismatch"),
    http: expectedStatus(409, "lease_holder_mismatch"),
  },
  cancel_ack_conflict: {
    nats: expectedStatus(409, "ack_conflict"),
    http: expectedStatus(409, "ack_conflict"),
  },
  cancel_reconcile_conflict: {
    nats: expectedStatus(409, "reconcile_conflict"),
    http: expectedStatus(409, "reconcile_conflict"),
  },
  cancel_parent_canceled_promise_create: {
    nats: expectedStatus(409, "parent_canceled"),
    http: expectedStatus(409, "parent_canceled"),
  },
  cancel_parent_canceled_task_create: {
    nats: expectedStatus(409, "parent_canceled"),
    http: expectedStatus(409, "parent_canceled"),
  },
};

function decisionFor(observed: Observed): string {
  switch (observed.outcome) {
    case "error":
      if (observed.status === 409 && observed.reason === VERSION_MISMATCH_CODE) {
        return "correct_request";
      }
      if (observed.signalCode === "expired" || observed.signalCode === "generation_closed") {
        return "correct_request";
      }
      if ([400, 401, 403, 422, 501].includes(observed.status)) return "correct_request";
      if ([404, 409].includes(observed.status)) return "reconcile";
      if ([0, 408, 429, 500, 503].includes(observed.status)) return "retry_same_identity";
      return "reconcile";
    case "unrecognized":
      if (observed.signalCode === "expired" || observed.signalCode === "generation_closed") {
        return "correct_request";
      }
      return "reconcile";
    case "network":
      if (observed.timeout) return "reconcile";
      return observed.retryable ? "retry_same_identity" : "reconcile";
    case "decode_error":
      return "park";
    case "ok":
      return observed.followUp === "reconciles" ? "reconcile" : "stop";
    case "unexpected":
      throw new Error(`unmapped SDK outcome: ${observed.name}: ${observed.message}`);
  }
}

// ---------------------------------------------------------------------------
// Fake transports
// ---------------------------------------------------------------------------

interface FakeNatsReply {
  data?: Uint8Array;
  headers?: { code?: number; description?: string };
  never?: boolean;
}

function natsNetwork(reply: FakeNatsReply): NatsNetwork {
  const subscription = {
    unsubscribe: () => undefined,
    async *[Symbol.asyncIterator]() {
      if (reply.never) {
        await new Promise<never>(() => undefined);
        return;
      }
      yield { data: reply.data ?? new Uint8Array(), headers: reply.headers };
    },
  };
  const nc = {
    subscribe: (() => subscription) as unknown as NatsConnection["subscribe"],
    publish: () => undefined,
  } as unknown as NatsConnection;
  const Ctor = NatsNetwork as unknown as new (
    nc: NatsConnection,
    origin: string,
  ) => NatsNetwork;
  return new Ctor(nc, "test-origin");
}

function corruptPromise(id: string): Record<string, unknown> {
  return {
    id,
    state: "pending",
    param: { data: "bm90IGpzb24" },
    value: {},
    tags: {},
    timeoutAt: 1,
    createdAt: 1,
  };
}

function connectErrorData(entry: FixtureEntry): Record<string, string> {
  const described = entry.sdk_errors.typescript ?? "";
  const data: Record<string, string> = { message: `fixture ${entry.id}` };
  const code = /data\.code ([A-Za-z0-9_]+)/.exec(described)?.[1];
  const reason = entry.nats?.data_reason;
  if (code !== undefined) data["code"] = code;
  if (reason !== undefined) {
    data["reason"] = reason;
    // The engine's version-admission refusal carries the same token as its
    // code and reason. Keep both fields when the fixture names only one.
    if (data["code"] === undefined) data["code"] = reason;
  }
  return data;
}

function natsReplyFor(entry: FixtureEntry): FakeNatsReply {
  const spec = entry.nats;
  if (spec === null) throw new Error(`entry ${entry.id} has no NATS reply`);
  if (spec.reply === "none") return { never: true };
  if (spec.status_header !== undefined) {
    return {
      data: new Uint8Array(),
      headers: {
        code: spec.status_header,
        description: spec.description ?? "",
      },
    };
  }

  let data: unknown;
  if (spec.data_shape === "string") {
    data = `fixture ${entry.id}`;
  } else if (spec.data_shape === "connect_error") {
    data = connectErrorData(entry);
  } else if (entry.id.startsWith("signal_") || entry.id.startsWith("cancel_")) {
    data = connectErrorData(entry);
  } else if (entry.id === "corrupt_payload_value_decode") {
    data = { promise: corruptPromise("corrupt-nats") };
  } else {
    data = {};
  }

  return {
    data: te.encode(
      JSON.stringify({
        kind: spec.kind ?? "",
        head: {
          corrId: spec.corrId ?? "corr",
          status: spec.status,
          version: VERSION,
        },
        data,
      }),
    ),
  };
}

interface HttpReplyPlan {
  status: number;
  body: unknown;
  connectionRefused?: boolean;
  hang?: boolean;
}

function httpPlanFor(entry: FixtureEntry): HttpReplyPlan {
  const spec = entry.http;
  if (spec === null) throw new Error(`entry ${entry.id} has no HTTP reply`);
  if (spec.error === "connection_refused") {
    return { status: 0, body: null, connectionRefused: true };
  }
  if (spec.reply === "none") {
    return { status: 0, body: null, hang: true };
  }
  if (spec.status === null) throw new Error(`entry ${entry.id} has no HTTP status`);
  if (spec.status >= 400) {
    const errorData = connectErrorData(entry);
    if (spec.message_prefix !== undefined) {
      return {
        status: spec.status,
        body: { code: spec.code, message: `${spec.message_prefix}fixture ${entry.id}` },
      };
    }
    if (entry.id.startsWith("signal_") || entry.id.startsWith("cancel_")) {
      // The Connect bridge formats engine refusals as
      // `<operation> failed: <code>: <detail>`.
      const code = errorData["code"];
      const fallback = `${entry.operation} failed`;
      const message = code === undefined
        ? `${fallback}: fixture ${entry.id}`
        : `${fallback}: ${code}: fixture ${entry.id}`;
      return { status: spec.status, body: { code: spec.code, message } };
    }
    return {
      status: spec.status,
      body: { code: spec.code, message: `fixture ${entry.id}` },
    };
  }
  if (entry.id === "corrupt_payload_value_decode") {
    return {
      status: spec.status,
      body: { promise: corruptPromise("corrupt-http"), status: spec.status },
    };
  }
  return { status: spec.status, body: { status: spec.status } };
}

function stubFetch(plan: HttpReplyPlan): void {
  vi.stubGlobal(
    "fetch",
    vi.fn((_url: string, init?: RequestInit) => {
      if (plan.connectionRefused) {
        return Promise.reject(new TypeError("fetch failed"));
      }
      if (plan.hang) {
        return new Promise<Response>((_resolve, reject) => {
          const signal = init?.signal;
          if (!signal) return;
          signal.addEventListener("abort", () => {
            reject(new DOMException("aborted", "AbortError"));
          });
        });
      }
      return Promise.resolve(
        new Response(JSON.stringify(plan.body), {
          status: plan.status,
          headers: { "content-type": "application/json" },
        }),
      );
    }),
  );
}

function httpNetwork(requestTimeoutMs = 30_000): ConnectNetwork {
  return new ConnectNetwork(
    null as unknown as NatsNetwork,
    "http://engine.test",
    "test-origin",
    requestTimeoutMs,
  );
}

/**
 * Raw HTTP caller for operation families the SDK does not expose yet.
 *
 * ConnectNetwork routes only the kinds it knows, so a raw cancel request must
 * use fetch directly, the same way an application would before a cancel API
 * exists. The response shape matches what ConnectNetwork would surface.
 */
class RawHttpNetwork implements Network {
  async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    const res = await fetch("http://engine.test/raw", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(env),
    });
    const body = (await res.json()) as Record<string, unknown>;
    if (!res.ok) {
      const message =
        typeof body["message"] === "string" ? body["message"] : "http error";
      const code = /failed: ([a-z][a-z0-9_]*): /.exec(message)?.[1];
      const response = {
        kind: env.kind,
        head: { corrId: "", status: res.status, version: VERSION },
        data: { code, message },
      };
      throw Object.assign(new Error(`server error: status ${res.status}`), {
        response,
      });
    }
    return {
      kind: env.kind,
      head: { corrId: "", status: res.status, version: VERSION },
      data: body,
    } as unknown as ResponseEnvelope<R>;
  }

  subscribe(): Promise<() => void> {
    return Promise.resolve(() => undefined);
  }

  publish(): Promise<void> {
    return Promise.resolve();
  }

  close(): Promise<void> {
    return Promise.resolve();
  }
}

function requestFor(kind: string): RequestEnvelope<unknown> {
  switch (kind) {
    case "task.acquire":
      return { kind, head: HEAD, data: { id: "t", version: 1, pid: "p", ttl: 1000 } };
    case "task.heartbeat":
      return { kind, head: HEAD, data: { pid: "p", tasks: [{ id: "t", version: 1 }] } };
    case "task.suspend":
      return { kind, head: HEAD, data: { id: "t", version: 1, actions: [] } };
    case "task.fulfill":
      return {
        kind,
        head: HEAD,
        data: {
          id: "t",
          version: 1,
          action: {
            kind: "promise.settle",
            head: { corrId: "", version: VERSION },
            data: { id: "t", state: "resolved", value: {} },
          },
        },
      };
    case "task.release":
      return { kind, head: HEAD, data: { id: "t", version: 1 } };
    case "promise.settle":
      return { kind, head: HEAD, data: { id: "p", state: "resolved", value: {} } };
    case "promise.create":
      return {
        kind,
        head: HEAD,
        data: { id: "p", timeoutAt: 1, param: {}, tags: {} },
      };
    case "promise.get":
      return { kind, head: HEAD, data: { id: "p" } };
    case "task.create":
      return {
        kind,
        head: HEAD,
        data: {
          pid: "p",
          ttl: 1000,
          action: {
            kind: "promise.create",
            head: { corrId: "", version: VERSION },
            data: { id: "p", timeoutAt: 1, param: {}, tags: {} },
          },
        },
      };
    case "signal.send":
      return {
        kind,
        head: HEAD,
        data: {
          inbox: "inbox",
          signal: "signal",
          messageId: "message",
          payload: {},
        },
      };
    case "signal.receipt":
      return {
        kind,
        head: HEAD,
        data: { inbox: "inbox", signal: "signal", messageId: "message" },
      };
    case "signal.bind":
      return {
        kind,
        head: HEAD,
        data: { inbox: "inbox", generation: 1, taskId: "task" },
      };
    case "cancel.request":
      return {
        kind,
        head: HEAD,
        data: {
          id: "run",
          cancelId: "cancel",
          reason: { version: 1, code: "stop", detail: "" },
        },
      };
    case "cancel.get":
      return { kind, head: HEAD, data: { id: "run" } };
    case "cancel.ack":
      return {
        kind,
        head: HEAD,
        data: {
          id: "run",
          pid: "pid",
          version: 1,
          effect: { certainty: "none" },
          cleanup: { outcome: "completed" },
        },
      };
    case "cancel.reconcile":
      return {
        kind,
        head: HEAD,
        data: { id: "run", outcome: "no_effect", evidence: "" },
      };
    default:
      throw new Error(`no request fixture for ${kind}`);
  }
}

function networkForEntry(
  entry: FixtureEntry,
  transport: Transport,
  httpTimeoutMs: number,
): Network {
  if (transport === "nats") return natsNetwork(natsReplyFor(entry));
  stubFetch(httpPlanFor(entry));
  if (entry.id.startsWith("cancel_")) return new RawHttpNetwork();
  return httpNetwork(httpTimeoutMs);
}

async function sendForEntry(
  entry: FixtureEntry,
  transport: Transport,
  httpTimeoutMs: number,
): Promise<unknown> {
  const network = networkForEntry(entry, transport, httpTimeoutMs);
  const promises = new PromiseNamespace(network, defaultCodec);

  if (entry.operation.startsWith("promise.get followed by")) {
    const promise = await promises.get("p");
    return defaultCodec.decode(promise.param);
  }

  switch (entry.operation) {
    case "promise.settle":
      return promises.resolve("p", { ok: true });
    case "promise.create":
      return promises.create("p", { timeoutAt: Date.now() + 1000, param: { x: 1 } });
    case "promise.get":
      return promises.get("p");
    case "task.acquire":
    case "task.fulfill":
    case "task.suspend":
    case "task.heartbeat":
      return network.send(requestFor(entry.operation));
    case "task.create":
      return network.send(requestFor(entry.operation));
    case "signal.send":
    case "signal.receipt":
    case "signal.bind":
      return network.send(requestFor(entry.operation));
    case "cancel.request":
    case "cancel.get":
    case "cancel.ack":
    case "cancel.reconcile":
      return network.send(requestFor(entry.operation));
    default:
      return network.send(requestFor("promise.get"));
  }
}

function observeError(error: unknown): Observed {
  if (isUnrecognizedReply(error)) {
    return {
      outcome: "unrecognized",
      status: error.status,
      code: error.code,
      reason: error.reason,
      replyKind: error.replyKind,
      signalCode: signalErrorCode(error) ?? rawErrorCode(error),
    };
  }
  if (error instanceof SyntaxError) return { outcome: "decode_error" };
  if (error instanceof NetworkError) {
    return {
      outcome: "network",
      retryable: isInfrastructureError(error),
      timeout: /timed out|timeout/i.test(error.message),
    };
  }
  const status = statusOf(error);
  if (status !== undefined) {
    return expectedStatus(
      status,
      signalErrorCode(error) ?? rawErrorCode(error),
      taskErrorReason(error),
    );
  }
  return {
    outcome: "unexpected",
    name: error instanceof Error ? error.name : typeof error,
    message: error instanceof Error ? error.message : String(error),
  };
}

function taskErrorReason(error: unknown): string | undefined {
  const data = (
    error as { response?: { data?: unknown } } | undefined
  )?.response?.data;
  if (typeof data === "object" && data !== null) {
    const reason = (data as Record<string, unknown>)["reason"];
    if (typeof reason === "string") return reason;
  }
  return undefined;
}

function rawErrorCode(error: unknown): string | undefined {
  if (error instanceof CancellationError) return error.code;
  const data = isUnrecognizedReply(error)
    ? error.data
    : (error as { response?: { data?: unknown } } | undefined)?.response?.data;
  const cancelCodes = new Set([
    "not_found",
    "cancel_id_conflict",
    "unsupported_reason_version",
    "not_acquired",
    "lease_holder_mismatch",
    "ack_conflict",
    "reconcile_conflict",
    "parent_canceled",
  ]);
  let code: string | undefined;
  if (typeof data === "object" && data !== null) {
    const value = (data as Record<string, unknown>)["code"];
    if (typeof value === "string") code = value;
  } else if (typeof data === "string") {
    code = /failed: ([a-z][a-z0-9_]*): /.exec(data)?.[1];
  }
  if (code === undefined) {
    const message = error instanceof Error ? error.message : undefined;
    code = /failed: ([a-z][a-z0-9_]*): /.exec(message ?? "")?.[1];
  }
  return code !== undefined && cancelCodes.has(code) ? code : undefined;
}

async function observeTransport(
  entry: FixtureEntry,
  transport: Transport,
  httpTimeoutMs = 30_000,
): Promise<Observed> {
  try {
    await sendForEntry(entry, transport, httpTimeoutMs);
    return {
      outcome: "ok",
      followUp: entry.id === "lease_conflict_heartbeat" ? "continues" : "reconciles",
    };
  } catch (error) {
    return observeError(error);
  }
}

async function observeEntry(entry: FixtureEntry, transport: Transport): Promise<Observed> {
  if (entry.id !== "local_wait_timeout") {
    return observeTransport(entry, transport);
  }
  if (transport === "http") {
    return observeTransport(entry, transport, 5);
  }
  vi.useFakeTimers();
  try {
    const pending = observeTransport(entry, transport);
    await vi.advanceTimersByTimeAsync(30_000);
    return await pending;
  } finally {
    vi.useRealTimers();
  }
}

async function captureError(
  entry: FixtureEntry,
  transport: Transport,
  httpTimeoutMs = 30_000,
): Promise<unknown> {
  try {
    await sendForEntry(entry, transport, httpTimeoutMs);
  } catch (error) {
    return error;
  }
  throw new Error(`${entry.id} on ${transport} did not fail`);
}

function responseOf(error: unknown): {
  kind: string;
  head: { status: number };
  data: unknown;
} {
  const response = (
    error as {
      response?: { kind: string; head: { status: number }; data: unknown };
    }
  ).response;
  expect(response).toBeDefined();
  return response!;
}

function signalSurface(error: unknown): {
  status: number | undefined;
  code: string | undefined;
} {
  if (isUnrecognizedReply(error)) {
    return { status: error.status, code: signalErrorCode(error) };
  }
  const response = responseOf(error);
  return { status: response.head.status, code: signalErrorCode(error) };
}

// ---------------------------------------------------------------------------
// Worker harness
// ---------------------------------------------------------------------------

const MUTATING_KINDS = new Set([
  "promise.create",
  "promise.settle",
  "task.create",
  "task.acquire",
  "task.release",
  "task.heartbeat",
  "task.fulfill",
  "task.suspend",
  "schedule.create",
  "schedule.delete",
]);

class RoutedNetwork implements Network {
  readonly sent: string[] = [];

  constructor(
    private readonly targetKind: string,
    private readonly target: Network,
    private readonly fallback: LocalNetwork,
    private readonly recordOnly: ReadonlySet<string> = new Set(),
  ) {}

  async send<D, R>(
    env: RequestEnvelope<D>,
    options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>> {
    this.sent.push(env.kind);
    if (env.kind === this.targetKind) return this.target.send<D, R>(env, options);
    // A recorded-only request never reaches the engine, so a worker that
    // wrongly sends it cannot trigger a redelivery loop inside the test.
    if (this.recordOnly.has(env.kind)) throw new Error(`${env.kind} is recorded only`);
    return this.fallback.send<D, R>(env);
  }

  subscribe(subject: string, cb: (raw: Uint8Array) => void): Promise<() => void> {
    return this.fallback.subscribe(subject, cb);
  }

  publish(subject: string, data: Uint8Array): Promise<void> {
    return this.fallback.publish(subject, data);
  }

  close(): Promise<void> {
    return this.fallback.close();
  }
}

class FailFirstNetwork implements Network {
  private failed = false;

  constructor(
    private readonly error: unknown,
    private readonly fallback: LocalNetwork,
  ) {}

  async send<D, R>(
    env: RequestEnvelope<D>,
    options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>> {
    if (!this.failed) {
      this.failed = true;
      throw this.error;
    }
    return this.fallback.send<D, R>(env);
  }

  subscribe(subject: string, cb: (raw: Uint8Array) => void): Promise<() => void> {
    return this.fallback.subscribe(subject, cb);
  }

  publish(subject: string, data: Uint8Array): Promise<void> {
    return this.fallback.publish(subject, data);
  }

  close(): Promise<void> {
    return this.fallback.close();
  }
}

function executeMsg(taskId: string, version: number): Uint8Array {
  return te.encode(
    JSON.stringify({
      kind: "execute",
      head: { serverUrl: "" },
      data: { task: { id: taskId, version } },
    }),
  );
}

async function seedTask(
  network: LocalNetwork,
  taskId: string,
  fnName: string,
  group: string,
  pid: string,
  param: Value = defaultCodec.encode([]),
): Promise<void> {
  const action = {
    kind: "promise.create",
    head: { corrId: "", version: "" },
    data: {
      id: taskId,
      timeoutAt: Date.now() + 60_000,
      param,
      tags: { "workflow:fn": fnName, "workflow:target": `workers.${group}` },
    },
  };
  const response = await network.send<unknown, { task: { version: number } }>({
    kind: "task.create",
    head: HEAD,
    data: { pid, ttl: 60_000, action },
  });
  await network.send({
    kind: "task.release",
    head: HEAD,
    data: { id: taskId, version: response.data.task.version },
  });
}

async function taskState(
  network: LocalNetwork,
  taskId: string,
): Promise<{ state: string; version: number }> {
  const tasks = (
    network as unknown as {
      tasks: Map<string, { state: string; version: number }>;
    }
  ).tasks;
  const task = tasks.get(taskId);
  if (!task) throw new Error(`local task ${taskId} is missing`);
  return { state: task.state, version: task.version };
}

async function promiseState(
  network: LocalNetwork,
  promiseId: string,
): Promise<DurablePromise | undefined> {
  try {
    const response = await network.send<{ id: string }, { promise: DurablePromise }>({
      kind: "promise.get",
      head: HEAD,
      data: { id: promiseId },
    });
    return response.data.promise;
  } catch {
    return undefined;
  }
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

interface ScenarioControl {
  started?: Promise<void>;
  release?: () => void;
}

interface OperationSpec {
  kind: string;
  expectedHandlerCalls: number;
  register: (
    worker: Worker,
    calls: { count: number },
  ) => ScenarioControl | undefined;
}

function registerPlainOk(
  worker: Worker,
  calls: { count: number },
): undefined {
  worker.register("wf", async () => {
    calls.count++;
    return "done";
  });
  return undefined;
}

function registerPlainFailure(
  worker: Worker,
  calls: { count: number },
): undefined {
  worker.register(
    "wf",
    async () => {
      calls.count++;
      throw new Error("boom");
    },
    { retry: new Constant({ maxAttempts: 2, delayMs: 0 }) },
  );
  return undefined;
}

function registerGeneratorJournal(
  worker: Worker,
  calls: { count: number },
): undefined {
  worker.register("wf", function* () {
    calls.count++;
    return "done";
  });
  return undefined;
}

function registerGeneratorNow(
  worker: Worker,
  calls: { count: number },
): undefined {
  worker.register("wf", function* (ctx) {
    calls.count++;
    yield* ctx.now();
    return "done";
  });
  return undefined;
}

function registerGeneratorChild(
  worker: Worker,
  calls: { count: number },
): undefined {
  worker.register("wf", function* (ctx) {
    calls.count++;
    async function child(): Promise<number> {
      return 1;
    }
    yield* ctx.run(child);
    return "done";
  });
  return undefined;
}

function registerGeneratorSleep(
  worker: Worker,
  calls: { count: number },
): undefined {
  worker.register("wf", function* (ctx) {
    calls.count++;
    yield* ctx.sleep(60_000);
    return "done";
  });
  return undefined;
}

function registerGatedHandler(
  worker: Worker,
  calls: { count: number },
): ScenarioControl {
  let markStarted: () => void = () => undefined;
  let releaseGate: () => void = () => undefined;
  const started = new Promise<void>((resolve) => {
    markStarted = resolve;
  });
  const gate = new Promise<void>((resolve) => {
    releaseGate = resolve;
  });
  worker.register("wf", async () => {
    calls.count++;
    markStarted();
    await gate;
    return "done";
  });
  return { started, release: () => releaseGate() };
}

const OPERATIONS: OperationSpec[] = [
  { kind: "task.acquire", expectedHandlerCalls: 0, register: registerPlainOk },
  { kind: "task.heartbeat", expectedHandlerCalls: 1, register: registerGatedHandler },
  { kind: "task.suspend", expectedHandlerCalls: 1, register: registerGeneratorSleep },
  { kind: "task.fulfill", expectedHandlerCalls: 1, register: registerPlainOk },
  { kind: "task.release", expectedHandlerCalls: 1, register: registerPlainFailure },
  { kind: "promise.settle", expectedHandlerCalls: 1, register: registerGeneratorNow },
  { kind: "promise.create", expectedHandlerCalls: 1, register: registerGeneratorChild },
  { kind: "promise.get", expectedHandlerCalls: 0, register: registerGeneratorJournal },
];

const OTHER_OPERATION: Record<string, string> = {
  "task.acquire": "promise.get",
  "task.heartbeat": "task.release",
  "task.suspend": "task.fulfill",
  "task.fulfill": "task.suspend",
  "task.release": "task.acquire",
  "promise.settle": "promise.get",
  "promise.create": "promise.settle",
  "promise.get": "promise.create",
  "task.create": "task.acquire",
};

type BadVariant =
  | { name: string; kind: "status"; status: number }
  | { name: string; kind: "unknown_kind" }
  | { name: string; kind: "wrong_operation" }
  | { name: string; kind: "malformed_body" };

const BAD_VARIANTS: BadVariant[] = [
  ...[299, 302, 418, 599].map((status) => ({
    name: `status ${status}`,
    kind: "status" as const,
    status,
  })),
  { name: "unknown kind", kind: "unknown_kind" },
  { name: "different operation", kind: "wrong_operation" },
  { name: "malformed body", kind: "malformed_body" },
];

function promiseRecord(id: string): Record<string, unknown> {
  return {
    id,
    state: "pending",
    param: {},
    value: {},
    tags: {},
    timeoutAt: 1,
    createdAt: 1,
  };
}

function taskRecord(): Record<string, unknown> {
  return { id: "t", state: "acquired", version: 1, resumes: [] };
}

function validDataFor(kind: string): Record<string, unknown> {
  switch (kind) {
    case "promise.get":
    case "promise.create":
    case "promise.settle":
      return { promise: promiseRecord("p") };
    case "task.acquire":
    case "task.create":
      return { task: taskRecord(), promise: promiseRecord("t"), preload: [] };
    case "task.fulfill":
      return { promise: promiseRecord("t") };
    default:
      return {};
  }
}

function validHttpBodyFor(kind: string): Record<string, unknown> {
  return { ...validDataFor(kind), status: 200 };
}

function badNatsReply(kind: string, variant: BadVariant): FakeNatsReply {
  let replyKind = kind;
  let status = 200;
  let data: unknown = validDataFor(kind);
  if (variant.kind === "status") status = variant.status;
  if (variant.kind === "unknown_kind") replyKind = "future.kind";
  if (variant.kind === "wrong_operation") replyKind = OTHER_OPERATION[kind]!;
  if (variant.kind === "malformed_body") data = "not an object";
  return {
    data: te.encode(
      JSON.stringify({
        kind: replyKind,
        head: { corrId: "corr", status, version: VERSION },
        data,
      }),
    ),
  };
}

function badHttpPlan(kind: string, variant: BadVariant): HttpReplyPlan {
  if (variant.kind === "status") {
    return {
      status: variant.status,
      body:
        variant.status >= 400
          ? { code: "invalid_argument", message: "fixture" }
          : validHttpBodyFor(kind),
    };
  }
  if (variant.kind === "unknown_kind") {
    return { status: 200, body: { ...validHttpBodyFor(kind), kind: "future.kind" } };
  }
  if (variant.kind === "wrong_operation") {
    return {
      status: 200,
      body: { ...validHttpBodyFor(kind), kind: OTHER_OPERATION[kind]! },
    };
  }
  return { status: 200, body: "not an object" };
}

function targetFor(
  kind: string,
  variant: BadVariant,
  transport: Transport,
): Network {
  if (transport === "nats") return natsNetwork(badNatsReply(kind, variant));
  stubFetch(badHttpPlan(kind, variant));
  return httpNetwork();
}

function fixtureTarget(entry: FixtureEntry, transport: Transport): Network {
  if (transport === "nats") return natsNetwork(natsReplyFor(entry));
  stubFetch(httpPlanFor(entry));
  return httpNetwork();
}

interface WorkerRunResult {
  sent: string[];
  calls: number;
  fallback: LocalNetwork;
  taskId: string;
}

async function runWorkerScenario(options: {
  targetKind: string;
  target: Network;
  spec: OperationSpec;
  param?: Value;
  recordOnly?: string[];
}): Promise<WorkerRunResult> {
  const fallback = new LocalNetwork();
  const taskId = "task";
  const group = "g";
  const pid = "pid";
  await seedTask(fallback, taskId, "wf", group, pid, options.param);
  const network = new RoutedNetwork(
    options.targetKind,
    options.target,
    fallback,
    new Set(options.recordOnly ?? []),
  );
  const worker = Worker.createLocal(network, group, pid, { ttl: 60_000 });
  const calls = { count: 0 };
  const control = options.spec.register(worker, calls);
  await worker.start();
  await fallback.publish(`workers.${group}`, executeMsg(taskId, 1));

  if (options.spec.kind === "task.heartbeat") {
    if (!control?.started || !control.release) {
      throw new Error("heartbeat scenario requires a gated handler");
    }
    await control.started;
    const task = await taskState(fallback, taskId);
    await (
      worker as unknown as {
        sendHeartbeat(id: string, version: number): Promise<void>;
      }
    ).sendHeartbeat(taskId, task.version);
    control.release();
    await sleep(20);
  } else {
    await sleep(30);
  }

  await worker.stop();
  return { sent: network.sent, calls: calls.count, fallback, taskId };
}

function assertNoMutatingRequestAfter(sent: string[], targetKind: string): void {
  const index = sent.indexOf(targetKind);
  expect(index, `worker never sent ${targetKind}: ${sent.join(", ")}`).toBeGreaterThanOrEqual(0);
  const after = sent.slice(index + 1).filter((kind) => MUTATING_KINDS.has(kind));
  expect(after).toEqual([]);
}

async function assertNoSettlement(result: WorkerRunResult): Promise<void> {
  expect((await taskState(result.fallback, result.taskId)).state).not.toBe("fulfilled");
  expect((await promiseState(result.fallback, result.taskId))?.state).toBe("pending");
}

// ---------------------------------------------------------------------------
// Fixture tests
// ---------------------------------------------------------------------------

describe("error decision fixture", () => {
  it("has unique entry ids", () => {
    const ids = FIXTURE.entries.map((entry) => entry.id);
    expect(new Set(ids).size).toBe(ids.length);
  });

  it("is covered exactly by the TypeScript expectations", () => {
    expect(new Set(Object.keys(EXPECTATIONS))).toEqual(new Set(ENTRIES.keys()));
    for (const entry of FIXTURE.entries) {
      const expected = EXPECTATIONS[entry.id]!;
      for (const transport of ["nats", "http"] as const) {
        const expectedTransport = expected[transport] !== undefined;
        expect(
          expectedTransport,
          `${entry.id} ${transport}: expectation transport does not match fixture`,
        ).toBe(entry[transport] !== null);
      }
    }
  });

  it("forbids an irreversible effect for every entry", () => {
    for (const entry of FIXTURE.entries) {
      expect(entry.irreversible_effect_authorized, entry.id).toBe(false);
    }
  });

  for (const entry of FIXTURE.entries) {
    for (const transport of ["nats", "http"] as const) {
      if (entry[transport] === null) continue;
      it(`${entry.id} on ${transport} maps to the decision table`, async () => {
        const observed = await observeEntry(entry, transport);
        expect(observed).toEqual(EXPECTATIONS[entry.id]![transport]);
        if (entry.id.startsWith("signal_")) {
          const surface = signalSurface(await captureError(entry, transport));
          expect(surface.status).toBe(entry.nats!.status);
          expect(surface.code).toBe(connectErrorData(entry)["code"]);
        }
        if (entry.id === "lease_conflict_heartbeat") {
          // Known disagreement: a 200 heartbeat is treated as proof of renewal.
          expect(decisionFor(observed)).toBe("stop");
          expect(entry.safe_action).toBe("reconcile");
        } else {
          expect(decisionFor(observed)).toBe(entry.safe_action);
        }
      });
    }
  }
});

describe("fixture error surfaces", () => {
  it("keeps the engine response envelope on recognized errors", async () => {
    const malformed = await captureError(ENTRIES.get("malformed_input_request")!, "nats");
    expect(malformed).toBeInstanceOf(Error);
    expect(isUnrecognizedReply(malformed)).toBe(false);
    expect(responseOf(malformed)).toMatchObject({
      kind: "promise.settle",
      head: { status: 400 },
      data: "fixture malformed_input_request",
    });
    expect(isInfrastructureError(malformed)).toBe(false);

    const missing = await captureError(ENTRIES.get("missing_evidence_promise_get")!, "http");
    expect(responseOf(missing)).toMatchObject({
      kind: "promise.get",
      head: { status: 404 },
    });

    const conflict = await captureError(ENTRIES.get("lease_conflict_fulfill")!, "http");
    expect(responseOf(conflict)).toMatchObject({
      kind: "task.fulfill",
      head: { status: 409 },
    });

    const unavailable = await captureError(ENTRIES.get("unavailable_engine_http_503")!, "http");
    expect(responseOf(unavailable)).toMatchObject({
      kind: "promise.get",
      head: { status: 503 },
    });
    expect(isInfrastructureError(unavailable)).toBe(true);
  });

  it("keeps structured engine error codes on NATS", async () => {
    const invalidVersion = await captureError(
      ENTRIES.get("malformed_input_function_version")!,
      "nats",
    );
    expect(isUnrecognizedReply(invalidVersion)).toBe(false);
    expect(responseOf(invalidVersion)).toMatchObject({
      kind: "promise.create",
      head: { status: 400 },
      data: { code: "invalid_function_version" },
    });

    const mismatch = await captureError(
      ENTRIES.get("lease_conflict_task_acquire_version_mismatch")!,
      "nats",
    );
    expect(isUnrecognizedReply(mismatch)).toBe(false);
    expect(responseOf(mismatch)).toMatchObject({
      kind: "task.acquire",
      head: { status: 409 },
      data: { reason: "version_mismatch" },
    });
  });

  it("uses the version_mismatch reason to correct task.acquire on both transports", async () => {
    const entry = ENTRIES.get("lease_conflict_task_acquire_version_mismatch")!;
    expect(entry.safe_action).toBe("correct_request");
    for (const transport of ["nats", "http"] as const) {
      const error = await captureError(entry, transport);
      expect(responseOf(error)).toMatchObject({
        kind: "task.acquire",
        head: { status: 409 },
        data: { reason: VERSION_MISMATCH_CODE },
      });
      expect(taskErrorReason(error)).toBe(VERSION_MISMATCH_CODE);
      expect(decisionFor(observeError(error))).toBe("correct_request");
    }
  });

  it("keeps unknown or ambiguous task ownership conflicts in reconcile", async () => {
    const base = ENTRIES.get("lease_conflict_task_acquire_version_mismatch")!;
    const unknownReason: FixtureEntry = {
      ...base,
      nats: { kind: "task.acquire", status: 409, data_shape: "connect_error" },
      http: { status: 409, code: "already_exists", body_shape: "connect_error" },
    };
    for (const transport of ["nats", "http"] as const) {
      const observed = await observeEntry(unknownReason, transport);
      expect(observed).toMatchObject({ outcome: "error", status: 409 });
      if (observed.outcome === "error") expect(observed.reason).toBeUndefined();
      expect(decisionFor(observed)).toBe("reconcile");
    }

    for (const id of ["lease_conflict_fulfill", "lease_conflict_suspend"]) {
      const entry = ENTRIES.get(id)!;
      expect(entry.safe_action).toBe("reconcile");
      for (const transport of ["nats", "http"] as const) {
        const observed = await observeEntry(entry, transport);
        expect(observed).toMatchObject({ outcome: "error", status: 409 });
        expect(decisionFor(observed)).toBe("reconcile");
      }
    }

    const ambiguous = ENTRIES.get("unknown_future_error")!;
    expect(ambiguous.ambiguous).toBe(true);
    for (const transport of ["nats", "http"] as const) {
      expect(decisionFor(await observeEntry(ambiguous, transport))).toBe("reconcile");
    }
  });

  it("exposes the unknown status and Connect code", async () => {
    const entry = ENTRIES.get("unknown_future_error")!;
    const nats = await captureError(entry, "nats");
    expect(nats).toBeInstanceOf(UnrecognizedReplyError);
    expect(nats).toMatchObject({
      transport: "nats",
      reason: "status",
      status: 418,
      kind: "promise.get",
      replyKind: "promise.get",
    });

    const http = await captureError(entry, "http");
    expect(http).toBeInstanceOf(UnrecognizedReplyError);
    expect(http).toMatchObject({
      transport: "http",
      reason: "code",
      status: 400,
      kind: "promise.get",
      code: "future_code",
    });
  });

  it("keeps the transport failure details", async () => {
    const noResponder = await captureError(
      ENTRIES.get("unavailable_engine_nats_no_responder")!,
      "nats",
    );
    expect(noResponder).toBeInstanceOf(NetworkError);
    expect((noResponder as Error).message).toBe("NATS request failed: no responders");

    const refused = await captureError(
      ENTRIES.get("unavailable_engine_http_connect")!,
      "http",
    );
    expect(refused).toBeInstanceOf(NetworkError);
    expect((refused as Error).message).toMatch(/^HTTP request to http:\/\/engine\.test\/.* failed$/);

    const httpTimeout = await captureError(
      ENTRIES.get("local_wait_timeout")!,
      "http",
      5,
    );
    expect(httpTimeout).toBeInstanceOf(NetworkError);
    expect((httpTimeout as Error).message).toMatch(/timed out after 5 ms/);

    vi.useFakeTimers();
    try {
      const pending = captureError(ENTRIES.get("local_wait_timeout")!, "nats");
      await vi.advanceTimersByTimeAsync(30_000);
      const natsTimeout = await pending;
      expect(natsTimeout).toBeInstanceOf(NetworkError);
      expect((natsTimeout as Error).message).toBe("reply timeout after 30s");
    } finally {
      vi.useRealTimers();
    }
  });
});

// ---------------------------------------------------------------------------
// Worker fixture outcomes
// ---------------------------------------------------------------------------

interface WorkerEntryExpectation {
  handlerCalls: number;
  releases: number;
  fulfills: number;
  fulfillState?: "resolved" | "rejected";
  taskState: string;
}

const WORKER_EXPECTATIONS: Record<string, WorkerEntryExpectation> = {
  malformed_input_request: {
    handlerCalls: 1,
    releases: 0,
    fulfills: 0,
    taskState: "acquired",
  },
  quota_state_payload_limit: {
    handlerCalls: 1,
    releases: 0,
    fulfills: 0,
    taskState: "acquired",
  },
  unavailable_engine_nats_no_responder: {
    handlerCalls: 0,
    releases: 0,
    fulfills: 0,
    taskState: "pending",
  },
  unavailable_engine_http_connect: {
    handlerCalls: 0,
    releases: 0,
    fulfills: 0,
    taskState: "pending",
  },
  unavailable_engine_http_503: {
    handlerCalls: 0,
    releases: 0,
    fulfills: 0,
    taskState: "pending",
  },
  missing_evidence_promise_get: {
    handlerCalls: 1,
    releases: 0,
    fulfills: 1,
    fulfillState: "resolved",
    taskState: "fulfilled",
  },
  missing_evidence_task_acquire: {
    handlerCalls: 0,
    releases: 0,
    fulfills: 0,
    taskState: "pending",
  },
  lease_conflict_fulfill: {
    handlerCalls: 1,
    releases: 0,
    fulfills: 1,
    taskState: "acquired",
  },
  lease_conflict_suspend: {
    handlerCalls: 1,
    releases: 0,
    fulfills: 0,
    taskState: "acquired",
  },
  lease_conflict_heartbeat: {
    handlerCalls: 1,
    releases: 0,
    fulfills: 1,
    fulfillState: "resolved",
    taskState: "fulfilled",
  },
  corrupt_payload_value_decode: {
    handlerCalls: 0,
    releases: 0,
    fulfills: 1,
    fulfillState: "rejected",
    taskState: "fulfilled",
  },
  unknown_future_error: {
    handlerCalls: 1,
    releases: 0,
    fulfills: 1,
    taskState: "acquired",
  },
  local_wait_timeout: {
    handlerCalls: 2,
    releases: 1,
    fulfills: 2,
    fulfillState: "resolved",
    taskState: "fulfilled",
  },
};

const WORKER_OPERATION: Record<string, string> = {
  malformed_input_request: "promise.settle",
  quota_state_payload_limit: "promise.create",
  unavailable_engine_nats_no_responder: "task.acquire",
  unavailable_engine_http_connect: "task.acquire",
  unavailable_engine_http_503: "task.acquire",
  missing_evidence_promise_get: "promise.get",
  missing_evidence_task_acquire: "task.acquire",
  lease_conflict_fulfill: "task.fulfill",
  lease_conflict_suspend: "task.suspend",
  lease_conflict_heartbeat: "task.heartbeat",
  corrupt_payload_value_decode: "promise.get",
  unknown_future_error: "task.fulfill",
  local_wait_timeout: "task.fulfill",
};

const WORKER_SPECS: Record<string, OperationSpec> = {
  "promise.settle": {
    kind: "promise.settle",
    expectedHandlerCalls: 1,
    register: registerGeneratorNow,
  },
  "promise.create": {
    kind: "promise.create",
    expectedHandlerCalls: 1,
    register: registerGeneratorChild,
  },
  "promise.get": {
    kind: "promise.get",
    expectedHandlerCalls: 0,
    register: registerGeneratorJournal,
  },
  "task.acquire": {
    kind: "task.acquire",
    expectedHandlerCalls: 0,
    register: registerPlainOk,
  },
  "task.fulfill": {
    kind: "task.fulfill",
    expectedHandlerCalls: 1,
    register: registerPlainOk,
  },
  "task.suspend": {
    kind: "task.suspend",
    expectedHandlerCalls: 1,
    register: registerGeneratorSleep,
  },
  "task.heartbeat": {
    kind: "task.heartbeat",
    expectedHandlerCalls: 1,
    register: registerGatedHandler,
  },
};

async function runWorkerEntry(
  entry: FixtureEntry,
  transport: Transport,
): Promise<WorkerRunResult> {
  const operation = WORKER_OPERATION[entry.id];
  if (operation === undefined) throw new Error(`no worker mapping for ${entry.id}`);
  const spec = WORKER_SPECS[operation]!;
  const fallback = new LocalNetwork();
  let target: Network;
  let param: Value | undefined;

  if (entry.id === "local_wait_timeout") {
    target = new FailFirstNetwork(new NetworkError("reply timeout after 30s"), fallback);
  } else {
    target = fixtureTarget(entry, transport);
  }
  if (entry.id === "corrupt_payload_value_decode") {
    param = { data: "bm90IGpzb24" };
  }

  const taskId = "task";
  const group = "g";
  const pid = "pid";
  await seedTask(fallback, taskId, "wf", group, pid, param);
  const network = new RoutedNetwork(operation, target, fallback);
  const worker = Worker.createLocal(network, group, pid, { ttl: 60_000 });
  const calls = { count: 0 };
  const control = spec.register(worker, calls);
  await worker.start();
  await fallback.publish(`workers.${group}`, executeMsg(taskId, 1));

  if (operation === "task.heartbeat") {
    if (!control?.started || !control.release) {
      throw new Error("heartbeat scenario requires a gated handler");
    }
    await control.started;
    const task = await taskState(fallback, taskId);
    await (
      worker as unknown as {
        sendHeartbeat(id: string, version: number): Promise<void>;
      }
    ).sendHeartbeat(taskId, task.version);
    control.release();
    await sleep(20);
  } else {
    await sleep(40);
  }

  await worker.stop();
  return { sent: network.sent, calls: calls.count, fallback, taskId };
}

describe("worker handling of fixture entries", () => {
  for (const entry of FIXTURE.entries) {
    if (entry.id === "malformed_input_envelope") continue;
    const expected = WORKER_EXPECTATIONS[entry.id];
    if (expected === undefined) continue;

    for (const transport of ["nats", "http"] as const) {
      if (entry[transport] === null) continue;
      it(`${entry.id} on ${transport} does not authorize another effect`, async () => {
        const result = await runWorkerEntry(entry, transport);
        expect(result.calls).toBe(expected.handlerCalls);
        expect(result.sent.filter((kind) => kind === "task.release")).toHaveLength(
          expected.releases,
        );
        expect(result.sent.filter((kind) => kind === "task.fulfill")).toHaveLength(
          expected.fulfills,
        );
        expect((await taskState(result.fallback, result.taskId)).state).toBe(
          expected.taskState,
        );
        if (expected.fulfillState !== undefined) {
          expect((await promiseState(result.fallback, result.taskId))?.state).toBe(
            expected.fulfillState,
          );
        }
      });
    }
  }
});

// ---------------------------------------------------------------------------
// Unrecognized replies on every worker operation
// ---------------------------------------------------------------------------

describe("unrecognized replies never authorize an irreversible effect", () => {
  for (const operation of OPERATIONS) {
    for (const variant of BAD_VARIANTS) {
      for (const transport of ["nats", "http"] as const) {
        it(`${operation.kind} ${variant.name} on ${transport} is rejected and stops the worker`, async () => {
          const target = targetFor(operation.kind, variant, transport);
          const expectedReason =
            variant.kind === "status"
              ? "status"
              : variant.kind === "unknown_kind"
                ? "kind"
                : variant.kind === "wrong_operation"
                  ? "operation"
                  : "malformed_body";

          await expect(target.send(requestFor(operation.kind))).rejects.toMatchObject({
            name: "UnrecognizedReplyError",
            reason: expectedReason,
          });

          const result = await runWorkerScenario({
            targetKind: operation.kind,
            target,
            spec: operation,
          });
          expect(result.calls).toBe(operation.expectedHandlerCalls);
          assertNoMutatingRequestAfter(result.sent, operation.kind);
          await assertNoSettlement(result);
        });
      }
    }
  }

  // The worker never sends task.create, but a direct caller can.
  for (const variant of BAD_VARIANTS) {
    for (const transport of ["nats", "http"] as const) {
      it(`task.create ${variant.name} on ${transport} is rejected`, async () => {
        await expect(targetFor("task.create", variant, transport).send(requestFor("task.create")))
          .rejects.toBeInstanceOf(UnrecognizedReplyError);
      });
    }
  }

  for (const variant of BAD_VARIANTS) {
    it(`does not run a local child again after an unrecognized settle reply (${variant.name})`, async () => {
      const childCalls = { count: 0 };
      const spec: OperationSpec = {
        kind: "promise.settle",
        expectedHandlerCalls: 1,
        register: (worker, calls) => {
          async function child(): Promise<number> {
            childCalls.count++;
            return 1;
          }
          worker.register("child", child, {
            retry: new Constant({ maxAttempts: 3, delayMs: 0 }),
          });
          worker.register("wf", function* (ctx) {
            calls.count++;
            yield* ctx.run(child);
            return "done";
          });
          return undefined;
        },
      };

      const result = await runWorkerScenario({
        targetKind: "promise.settle",
        target: targetFor("promise.settle", variant, "nats"),
        spec,
      });

      expect(result.calls).toBe(1);
      expect(childCalls.count).toBe(1);
      expect(result.sent.filter((kind) => kind === "promise.settle")).toHaveLength(1);
      assertNoMutatingRequestAfter(result.sent, "promise.settle");
      await assertNoSettlement(result);
    });

    for (const targetKind of ["promise.create", "promise.settle"]) {
      it(`does not release a task after an unrecognized ${targetKind} reply for a version marker (${variant.name})`, async () => {
        const spec: OperationSpec = {
          kind: targetKind,
          expectedHandlerCalls: 1,
          register: (worker, calls) => {
            worker.register("wf", function* (ctx) {
              calls.count++;
              yield* ctx.version("change", 1);
              return "done";
            });
            return undefined;
          },
        };

        const result = await runWorkerScenario({
          targetKind,
          target: targetFor(targetKind, variant, "nats"),
          spec,
          recordOnly: ["task.release"],
        });

        expect(result.calls).toBe(1);
        assertNoMutatingRequestAfter(result.sent, targetKind);
        await assertNoSettlement(result);
      });
    }
  }

  it("does not treat an unrecognized status as retryable infrastructure", () => {
    for (const status of [299, 302, 418, 599]) {
      const error = new UnrecognizedReplyError({
        transport: "nats",
        reason: "status",
        status,
        kind: "promise.settle",
      });
      expect(isInfrastructureError(error)).toBe(false);
      expect(statusOf(error)).toBeUndefined();
    }
  });

  it("treats a non-JSON NATS reply as unrecognized", async () => {
    const network = natsNetwork({ data: te.encode("{not json") });
    await expect(network.send(requestFor("promise.get"))).rejects.toMatchObject({
      name: "UnrecognizedReplyError",
      reason: "malformed_body",
    });
  });

  it("rejects a non-string error body on a recognized status", async () => {
    const network = natsNetwork({
      data: te.encode(
        JSON.stringify({
          kind: "promise.get",
          head: { corrId: "c", status: 400, version: VERSION },
          data: {},
        }),
      ),
    });
    await expect(network.send(requestFor("promise.get"))).rejects.toMatchObject({
      name: "UnrecognizedReplyError",
      reason: "malformed_body",
    });
  });

  it("rejects a task reply whose parking record is malformed", async () => {
    const network = natsNetwork({
      data: te.encode(
        JSON.stringify({
          kind: "task.get",
          head: { corrId: "c", status: 200, version: VERSION },
          data: {
            task: {
              id: "t",
              state: "pending",
              version: 0,
              resumes: [],
              parked: {
                reason: "not_a_reason",
                function: "work",
                version: "v2",
                subject: "nats://workers.main.v2",
                dispatchCount: 1,
                lastDispatchAt: 1,
              },
            },
          },
        }),
      ),
    });
    await expect(
      network.send({ kind: "task.get", head: HEAD, data: { id: "t" } }),
    ).rejects.toMatchObject({
      name: "UnrecognizedReplyError",
      reason: "malformed_body",
    });
  });

  it("reports a worker.announce reply to another request as the wrong operation", async () => {
    const network = natsNetwork({
      data: te.encode(
        JSON.stringify({
          kind: "worker.announce",
          head: { corrId: "c", status: 200, version: VERSION },
          data: { reoffered: 0, truncated: false },
        }),
      ),
    });
    await expect(network.send(requestFor("promise.get"))).rejects.toMatchObject({
      name: "UnrecognizedReplyError",
      reason: "operation",
    });
  });

  it("does not turn an unrecognized settle reply into a retryable marker error", async () => {
    class UnrecognizedSettleNetwork extends LocalNetwork {
      override async send<D, R>(
        env: RequestEnvelope<D>,
      ): Promise<ResponseEnvelope<R>> {
        if (env.kind === "promise.settle") {
          throw new UnrecognizedReplyError({
            transport: "nats",
            reason: "status",
            status: 418,
            kind: "promise.settle",
          });
        }
        return super.send<D, R>(env);
      }
    }

    const network = new UnrecognizedSettleNetwork();
    await network.send({
      kind: "promise.create",
      head: HEAD,
      data: {
        id: "root",
        timeoutAt: Date.now() + 60_000,
        param: defaultCodec.encode([]),
        tags: { "workflow:fn": "wf" },
      },
    });
    const registry = new FunctionRegistry();
    registry.register("wf", function* (ctx: Context) {
      yield* ctx.now();
      return "done";
    });
    const ctx = new Context({
      corrId: "root",
      attempt: 0,
      network,
      codec: defaultCodec,
      pid: "p",
      ttl: 60_000,
      group: "g",
      registry,
    });
    const fn = registry.get("wf")!.fn as (
      ctx: Context,
    ) => Generator<CoroutineEffect, unknown, unknown>;

    await expect(
      runCoroutine("root", fn(ctx), {
        network,
        codec: defaultCodec,
        pid: "p",
        ttl: 60_000,
        group: "g",
        registry,
        preload: [],
      }),
    ).rejects.toBeInstanceOf(UnrecognizedReplyError);
  });

  it("does not wrap an unrecognized fulfill reply as a releasable error", async () => {
    const fallback = new LocalNetwork();
    const network: Network = {
      send: async () => {
        throw new UnrecognizedReplyError({
          transport: "nats",
          reason: "status",
          status: 418,
          kind: "task.fulfill",
        });
      },
      subscribe: (subject, cb) => fallback.subscribe(subject, cb),
      publish: (subject, data) => fallback.publish(subject, data),
      close: () => fallback.close(),
    };
    const worker = Worker.createLocal(network, "g", "pid");
    const fulfill = (
      worker as unknown as {
        fulfillTask(
          id: string,
          version: number,
          state: "resolved" | "rejected",
          value: Value,
        ): Promise<void>;
      }
    ).fulfillTask("t", 1, "resolved", {});
    await expect(fulfill).rejects.toBeInstanceOf(UnrecognizedReplyError);
  });

  it("does not run a non-idempotent handler when the inflight probe is unrecognized", async () => {
    const fallback = new LocalNetwork();
    const target: Network = {
      send: async () => {
        throw new UnrecognizedReplyError({
          transport: "nats",
          reason: "status",
          status: 418,
          kind: "promise.get",
        });
      },
      subscribe: (subject, cb) => fallback.subscribe(subject, cb),
      publish: (subject, data) => fallback.publish(subject, data),
      close: () => fallback.close(),
    };
    const network = new RoutedNetwork("promise.get", target, fallback);
    const worker = Worker.createLocal(network, "g", "pid", { ttl: 60_000 });
    let calls = 0;
    worker.register(
      "wf",
      async () => {
        calls++;
        return "done";
      },
      { idempotent: false },
    );
    await seedTask(fallback, "task", "wf", "g", "pid");
    await worker.start();
    await fallback.publish("workers.g", executeMsg("task", 1));
    await sleep(30);
    await worker.stop();

    expect(calls).toBe(0);
    expect(network.sent).toContain("promise.get");
    expect(network.sent).not.toContain("task.fulfill");
    expect(network.sent).not.toContain("task.release");
    await assertNoSettlement({ sent: network.sent, calls, fallback, taskId: "task" });
  });

  it("does not run a non-idempotent handler when the inflight marker create is unrecognized", async () => {
    const fallback = new LocalNetwork();
    const target: Network = {
      send: async () => {
        throw new UnrecognizedReplyError({
          transport: "nats",
          reason: "status",
          status: 418,
          kind: "promise.create",
        });
      },
      subscribe: (subject, cb) => fallback.subscribe(subject, cb),
      publish: (subject, data) => fallback.publish(subject, data),
      close: () => fallback.close(),
    };
    const network = new RoutedNetwork("promise.create", target, fallback);
    const worker = Worker.createLocal(network, "g", "pid", { ttl: 60_000 });
    let calls = 0;
    worker.register(
      "wf",
      async () => {
        calls++;
        return "done";
      },
      { idempotent: false },
    );
    await seedTask(fallback, "task", "wf", "g", "pid");
    await worker.start();
    await fallback.publish("workers.g", executeMsg("task", 1));
    await sleep(30);
    await worker.stop();

    expect(calls).toBe(0);
    expect(network.sent).toContain("promise.create");
    expect(network.sent).not.toContain("task.fulfill");
    expect(network.sent).not.toContain("task.release");
    await assertNoSettlement({ sent: network.sent, calls, fallback, taskId: "task" });
  });

  it("does not retry a local child when its settlement reply is unrecognized", async () => {
    for (const transport of ["nats", "http"] as const) {
      let childCalls = 0;
      const spec: OperationSpec = {
        kind: "promise.settle",
        expectedHandlerCalls: 1,
        register: (worker, calls) => {
          worker.register("wf", function* (ctx) {
            calls.count++;
            async function child(): Promise<number> {
              childCalls++;
              return 1;
            }
            yield* ctx.run(child);
            return "done";
          });
          return undefined;
        },
      };
      const target = targetFor(
        "promise.settle",
        { name: "status 418", kind: "status", status: 418 },
        transport,
      );
      const result = await runWorkerScenario({
        targetKind: "promise.settle",
        target,
        spec,
      });
      expect(result.calls).toBe(1);
      expect(childCalls).toBe(1);
      expect(result.sent).not.toContain("task.fulfill");
      expect(result.sent).not.toContain("task.release");
      await assertNoSettlement(result);
    }
  });

  it("does not continue a local child after a recognized settlement refusal", async () => {
    let childCalls = 0;
    const spec: OperationSpec = {
      kind: "promise.settle",
      expectedHandlerCalls: 1,
      register: (worker, calls) => {
        worker.register("wf", function* (ctx) {
          calls.count++;
          async function child(): Promise<number> {
            childCalls++;
            return 1;
          }
          yield* ctx.run(child);
          return "done";
        });
        return undefined;
      },
    };
    const target = natsNetwork({
      data: te.encode(
        JSON.stringify({
          kind: "promise.settle",
          head: { corrId: "c", status: 400, version: VERSION },
          data: "bad request",
        }),
      ),
    });
    const result = await runWorkerScenario({
      targetKind: "promise.settle",
      target,
      spec,
    });
    expect(result.calls).toBe(1);
    expect(childCalls).toBe(1);
    expect(result.sent).not.toContain("task.fulfill");
    expect(result.sent).not.toContain("task.release");
    await assertNoSettlement(result);
  });

  it("does not treat an unrecognized kind or operation as a lease or a missing record", () => {
    for (const reason of ["kind", "operation", "malformed_body"] as const) {
      const error = new UnrecognizedReplyError({
        transport: "nats",
        reason,
        status: 404,
        kind: "promise.get",
      });
      expect(isInfrastructureError(error)).toBe(reason === "malformed_body");
      expect(statusOf(error)).toBeUndefined();
    }
  });

  it("ignores a 409 heartbeat only when it is a recognized conflict", async () => {
    const fallback = new LocalNetwork();
    const target: Network = {
      send: async () => {
        throw Object.assign(new Error("conflict"), { status: 409 });
      },
      subscribe: (subject, cb) => fallback.subscribe(subject, cb),
      publish: (subject, data) => fallback.publish(subject, data),
      close: () => fallback.close(),
    };
    const result = await runWorkerScenario({
      targetKind: "task.heartbeat",
      target,
      spec: {
        kind: "task.heartbeat",
        expectedHandlerCalls: 1,
        register: registerGatedHandler,
      },
    });
    expect(result.calls).toBe(1);
    expect(result.sent).toContain("task.heartbeat");
    expect(result.sent).not.toContain("task.fulfill");
    expect(result.sent).not.toContain("task.release");
  });
});

// ---------------------------------------------------------------------------
// Pinned disagreements and product decisions
// ---------------------------------------------------------------------------

describe("pinned SDK behavior", () => {
  it("pins that recognized 4xx replies share one plain Error type", async () => {
    const errors: unknown[] = [];
    for (const status of [400, 404, 409]) {
      const network = natsNetwork({
        data: te.encode(
          JSON.stringify({
            kind: "promise.get",
            head: { corrId: "c", status, version: VERSION },
            data: "fixture",
          }),
        ),
      });
      try {
        await network.send(requestFor("promise.get"));
      } catch (error) {
        errors.push(error);
      }
    }
    expect(errors).toHaveLength(3);
    for (const error of errors) {
      expect(error).toBeInstanceOf(Error);
      expect(isUnrecognizedReply(error)).toBe(false);
    }
    expect(errors[0]!.constructor).toBe(errors[1]!.constructor);
    expect(errors[1]!.constructor).toBe(errors[2]!.constructor);
    expect(decisionFor(observeError(errors[0]))).toBe("correct_request");
    expect(decisionFor(observeError(errors[1]))).toBe("reconcile");
    expect(decisionFor(observeError(errors[2]))).toBe("reconcile");
  });

  it("pins that a heartbeat 200 is accepted as lease renewal", async () => {
    for (const transport of ["nats", "http"] as const) {
      const entry = ENTRIES.get("lease_conflict_heartbeat")!;
      const result = await runWorkerEntry(entry, transport);
      expect(result.calls).toBe(1);
      expect(result.sent).toContain("task.heartbeat");
      expect(result.sent).toContain("task.fulfill");
      expect((await promiseState(result.fallback, result.taskId))?.state).toBe("resolved");
    }
  });

  it("pins that corrupt task input is settled rejected instead of parked", async () => {
    for (const transport of ["nats", "http"] as const) {
      const entry = ENTRIES.get("corrupt_payload_value_decode")!;
      const result = await runWorkerEntry(entry, transport);
      expect(result.calls).toBe(0);
      expect(result.sent).toContain("task.fulfill");
      expect((await promiseState(result.fallback, result.taskId))?.state).toBe("rejected");
    }
  });

  it("pins that a local wait timeout releases the task for redelivery", async () => {
    for (const transport of ["nats", "http"] as const) {
      const entry = ENTRIES.get("local_wait_timeout")!;
      const result = await runWorkerEntry(entry, transport);
      expect(result.calls).toBe(2);
      expect(result.sent).toContain("task.release");
      expect((await promiseState(result.fallback, result.taskId))?.state).toBe("resolved");
    }
  });

  it("pins that a malformed transport body keeps the legacy infrastructure classification", () => {
    const error = new UnrecognizedReplyError({
      transport: "nats",
      reason: "malformed_body",
      data: "not json",
    });
    expect(isInfrastructureError(error)).toBe(true);
    expect(isUnrecognizedReply(error)).toBe(true);
  });

  it("exposes the decode failure for a corrupt stored value", async () => {
    const entry = ENTRIES.get("corrupt_payload_value_decode")!;
    const network = natsNetwork(natsReplyFor(entry));
    const promise = await new PromiseNamespace(network, defaultCodec).get("p");
    expect(() => defaultCodec.decode(promise.param)).toThrow(SyntaxError);
    const decode = (() => {
      try {
        defaultCodec.decode(promise.param);
        return undefined;
      } catch (error) {
        return error;
      }
    })();
    expect(decode).toBeInstanceOf(SyntaxError);
    expect(decisionFor(observeError(decode))).toBe("park");
    expect(isInfrastructureError(decode)).toBe(false);
  });

  it("keeps a decode failure in the worker as ValueDecodeError", async () => {
    const error = new ValueDecodeError("p", "param", new SyntaxError("bad"));
    expect(error.name).toBe("ValueDecodeError");
    expect(error.promiseId).toBe("p");
    expect(error.field).toBe("param");
  });
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});
