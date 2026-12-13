/**
 * Durable signal inbox namespace.
 *
 * A logical inbox keeps named, repeated messages for one workflow across
 * worker replacements and generation rollover. Sends are deduplicated by
 * (inbox, signal, messageId); receives consume through a logical cursor.
 */

import { isProtectedCodec, type Codec } from "./codec.js";
import { UnsupportedEnvelope } from "./errors.js";
import { makeSignalBinding } from "./protection.js";
import type { Network } from "./network.js";
import type {
  RequestEnvelope,
  SignalBindData,
  SignalBindResponseData,
  SignalCloseData,
  SignalCloseResponseData,
  SignalDelivery,
  SignalReceipt,
  SignalReceiptData,
  SignalReceiptResponseData,
  SignalReceiveData,
  SignalReceiveResponseData,
  SignalSendData,
  SignalSendResponseData,
  Value,
} from "./wire.js";

export interface SignalSendOptions {
  /** Logical inbox name. */
  inbox: string;
  /** Named signal within the inbox. */
  signal: string;
  /** Caller idempotency identity within the signal. */
  messageId: string;
  /** Application payload, encoded with the client codec. Defaults to `{}`. */
  payload?: unknown;
  /** Absolute epoch-millisecond deadline. */
  timeoutAt?: number;
  /** Explicit generation address. Any non-active generation is refused. */
  generation?: number;
  /** Queue capacity set when the inbox is created. Default 1024. */
  inboxCapacity?: number;
  /** Per-signal queue capacity set when the inbox is created. Default 256. */
  signalCapacity?: number;
}

export interface SignalReceiveOptions {
  /** Logical inbox name. */
  inbox: string;
  /** Named signal to consume. */
  signal: string;
  /** Workflow task performing the receive. Required when `wait` is true. */
  taskId?: string;
  /** Task acquisition version. Required when `wait` is true. */
  version?: number;
  /** Generation performing the receive. Defaults to the active generation. */
  generation?: number;
  /** Zero-based consume position for this generation and signal. Defaults to 0. */
  cursor?: number;
  /** Suspend the task until a send arrives when no message is available. */
  wait?: boolean;
}

export interface SignalBindOptions {
  /** Logical inbox name. */
  inbox: string;
  /** Generation to activate or confirm. Must be 1 or greater. */
  generation: number;
  /** Workflow task that owns the generation. */
  taskId: string;
}

export interface SignalReceiptOptions {
  inbox: string;
  signal: string;
  messageId: string;
}

export interface SignalCloseOptions {
  inbox: string;
}

export interface SignalSendResult {
  receipt: SignalReceipt;
  duplicate: boolean;
  activeGeneration: number;
}

export interface SignalMessage<T> {
  receipt: SignalReceipt;
  /** Payload decoded with the client codec. */
  payload: T;
}

export interface SignalReceiveResult<T> {
  message: SignalMessage<T> | null;
  waiting: boolean;
  replay: boolean;
  activeGeneration: number;
  compacted: boolean;
  /** Retained receipt when a compacted replay has no payload. */
  receipt?: SignalReceipt;
}

export interface SignalBindResult {
  inbox: string;
  activeGeneration: number;
  taskId: string;
}

export interface SignalReceiptResult {
  receipt: SignalReceipt;
  activeGeneration: number;
}

export interface SignalCloseResult {
  inbox: string;
  state: string;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function toNumber(value: unknown): number {
  if (typeof value === "number") return value;
  if (typeof value === "string" && value !== "") {
    const parsed = Number(value);
    if (!Number.isNaN(parsed)) return parsed;
  }
  return 0;
}

/** Rejects a generation the engine would refuse before the request is sent. */
export function validateSignalGeneration(generation: number): void {
  if (!Number.isSafeInteger(generation) || generation < 1) {
    throw new RangeError(
      `signal generation must be a positive integer, got ${generation}`,
    );
  }
}

function normalizeSignalValue(value: unknown): Value {
  if (!isRecord(value)) return {};
  const headers =
    isRecord(value["headers"]) && Object.keys(value["headers"]).length > 0
      ? (value["headers"] as Record<string, string>)
      : undefined;
  const data = typeof value["data"] === "string" && value["data"] !== ""
    ? value["data"]
    : undefined;
  return {
    ...(headers !== undefined ? { headers } : {}),
    ...(data !== undefined ? { data } : {}),
  };
}

/**
 * Normalizes a receipt from either transport. Connect decodes uint64 fields
 * as JSON strings, so numeric fields accept both numbers and strings.
 */
export function normalizeSignalReceipt(value: unknown): SignalReceipt | undefined {
  if (!isRecord(value)) return undefined;
  if (
    typeof value["inbox"] !== "string" ||
    typeof value["signal"] !== "string" ||
    typeof value["messageId"] !== "string" ||
    typeof value["state"] !== "string" ||
    typeof value["payloadHash"] !== "string"
  ) {
    return undefined;
  }
  const timeoutAt = value["timeoutAt"];
  const deliveredAt = value["deliveredAt"];
  return {
    inbox: value["inbox"],
    signal: value["signal"],
    messageId: value["messageId"],
    sequence: toNumber(value["sequence"]),
    state: value["state"] as SignalReceipt["state"],
    payloadHash: value["payloadHash"],
    ...(timeoutAt !== undefined && timeoutAt !== null
      ? { timeoutAt: toNumber(timeoutAt) }
      : {}),
    acceptedAt: toNumber(value["acceptedAt"]),
    ...(deliveredAt !== undefined && deliveredAt !== null
      ? { deliveredAt: toNumber(deliveredAt) }
      : {}),
    deliveryCount: toNumber(value["deliveryCount"]),
    generation: toNumber(value["generation"]),
  };
}

/**
 * Normalizes a delivery. NATS returns a flattened receipt plus payload;
 * Connect returns `{ receipt, payload }`.
 */
export function normalizeSignalDelivery(value: unknown): SignalDelivery | undefined {
  if (!isRecord(value)) return undefined;
  const receipt = normalizeSignalReceipt(
    isRecord(value["receipt"]) ? value["receipt"] : value,
  );
  if (receipt === undefined) return undefined;
  return { receipt, payload: normalizeSignalValue(value["payload"]) };
}

/** Normalizes the payload of a signal.receive response on either transport. */
export function normalizeSignalReceiveData(
  value: SignalReceiveResponseData | Record<string, unknown>,
): SignalReceiveResponseData {
  const raw = value as Record<string, unknown>;
  const rawMessage = raw["message"];
  let message: SignalDelivery | null = null;
  if (rawMessage !== null) {
    const delivery = normalizeSignalDelivery(rawMessage);
    if (delivery === undefined) {
      throw new Error("signal.receive returned a malformed message");
    }
    message = delivery;
  }
  const receipt = normalizeSignalReceipt(raw["receipt"]);
  return {
    message,
    waiting: raw["waiting"] === true,
    replay: raw["replay"] === true,
    activeGeneration: toNumber(raw["activeGeneration"]),
    compacted: raw["compacted"] === true,
    ...(receipt !== undefined ? { receipt } : {}),
  };
}

/** Decodes a normalized receive response with the client codec. */
export function decodeSignalReceiveResult<T>(
  codec: Codec,
  data: SignalReceiveResponseData,
): SignalReceiveResult<T> {
  return {
    message: data.message === null
      ? null
      : { receipt: data.message.receipt, payload: codec.decode(data.message.payload) as T },
    waiting: data.waiting,
    replay: data.replay,
    activeGeneration: data.activeGeneration,
    compacted: data.compacted === true,
    ...(data.receipt !== undefined ? { receipt: data.receipt } : {}),
  };
}

function isPrebuiltValue(value: unknown): boolean {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return false;
  const record = value as Record<string, unknown>;
  const keys = Object.keys(record);
  if (keys.some((key) => key !== "headers" && key !== "data")) return false;
  if (keys.length === 0) return false;
  if (record["data"] !== undefined && typeof record["data"] !== "string") return false;
  if (record["headers"] !== undefined) {
    if (typeof record["headers"] !== "object" || record["headers"] === null) return false;
    if (!Object.values(record["headers"]).every((entry) => typeof entry === "string")) return false;
  }
  return true;
}

function signalIdentity(inbox: string, signal: string, messageId: string): string {
  return `signal:${JSON.stringify([inbox, signal, messageId])}`;
}

/** Decodes a signal receive response through a protected or clear codec. */
export async function decodeSignalReceiveResultAsync<T>(
  codec: Codec,
  data: SignalReceiveResponseData,
): Promise<SignalReceiveResult<T>> {
  if (!isProtectedCodec(codec) || data.message === null) {
    return decodeSignalReceiveResult<T>(codec, data);
  }
  const receipt = data.message.receipt;
  const payload = await codec.decodeAsync(data.message.payload, {
    promiseId: signalIdentity(receipt.inbox, receipt.signal, receipt.messageId),
    field: "signal",
    signalBinding: makeSignalBinding(receipt.inbox, receipt.signal, receipt.messageId),
  });
  return {
    message: { receipt, payload: payload as T },
    waiting: data.waiting,
    replay: data.replay,
    activeGeneration: data.activeGeneration,
    compacted: data.compacted === true,
    ...(data.receipt !== undefined ? { receipt: data.receipt } : {}),
  };
}

/** Client-side API for the durable signal inbox. */
export class SignalNamespace {
  constructor(
    private readonly network: Network,
    private readonly codec: Codec,
  ) {}

  /**
   * Sends a message. Retrying the same identity and payload returns the
   * original receipt with `duplicate: true` and never consumes a sequence.
   */
  async send(opts: SignalSendOptions): Promise<SignalSendResult> {
    if (isProtectedCodec(this.codec) && isPrebuiltValue(opts.payload)) {
      throw new UnsupportedEnvelope({
        reason: "invalid_value",
        origin: this.codec.origin,
        field: "signal",
      });
    }
    const payload = isProtectedCodec(this.codec)
      ? await this.codec.encodeAsync(
          opts.payload === undefined ? {} : opts.payload,
          {
            promiseId: signalIdentity(opts.inbox, opts.signal, opts.messageId),
            field: "signal",
            signalBinding: makeSignalBinding(opts.inbox, opts.signal, opts.messageId),
          },
        )
      : opts.payload !== undefined
        ? this.codec.encode(opts.payload)
        : undefined;
    const data: SignalSendData = {
      inbox: opts.inbox,
      signal: opts.signal,
      messageId: opts.messageId,
      ...(payload !== undefined ? { payload } : {}),
      ...(opts.timeoutAt !== undefined ? { timeoutAt: opts.timeoutAt } : {}),
      ...(opts.generation !== undefined ? { generation: opts.generation } : {}),
      ...(opts.inboxCapacity !== undefined ? { inboxCapacity: opts.inboxCapacity } : {}),
      ...(opts.signalCapacity !== undefined ? { signalCapacity: opts.signalCapacity } : {}),
    };
    const env: RequestEnvelope<SignalSendData> = {
      kind: "signal.send",
      head: { corrId: "", version: "" },
      data,
    };
    const resp = await this.network.send<SignalSendData, SignalSendResponseData>(env);
    const receipt = normalizeSignalReceipt(resp.data?.receipt);
    if (receipt === undefined) {
      throw new Error("signal.send returned a malformed receipt");
    }
    return {
      receipt,
      duplicate: resp.data.duplicate === true,
      activeGeneration: toNumber(resp.data.activeGeneration),
    };
  }

  /**
   * Consumes the next message for a signal. Repeating the same
   * `(generation, signal, cursor)` returns the same message with
   * `replay: true` and does not increase the delivery count.
   */
  async receive<T = unknown>(opts: SignalReceiveOptions): Promise<SignalReceiveResult<T>> {
    if (opts.generation !== undefined) {
      validateSignalGeneration(opts.generation);
    }
    const data: SignalReceiveData = {
      inbox: opts.inbox,
      signal: opts.signal,
      ...(opts.taskId !== undefined ? { taskId: opts.taskId } : {}),
      ...(opts.version !== undefined ? { version: opts.version } : {}),
      ...(opts.generation !== undefined ? { generation: opts.generation } : {}),
      ...(opts.cursor !== undefined ? { cursor: opts.cursor } : {}),
      ...(opts.wait !== undefined ? { wait: opts.wait } : {}),
    };
    const env: RequestEnvelope<SignalReceiveData> = {
      kind: "signal.receive",
      head: { corrId: "", version: "" },
      data,
    };
    const resp = await this.network.send<SignalReceiveData, SignalReceiveResponseData>(env);
    return decodeSignalReceiveResultAsync<T>(
      this.codec,
      normalizeSignalReceiveData(resp.data),
    );
  }

  /** Activates or confirms the generation that owns an inbox. */
  async bind(opts: SignalBindOptions): Promise<SignalBindResult> {
    validateSignalGeneration(opts.generation);
    const data: SignalBindData = {
      inbox: opts.inbox,
      generation: opts.generation,
      taskId: opts.taskId,
    };
    const env: RequestEnvelope<SignalBindData> = {
      kind: "signal.bind",
      head: { corrId: "", version: "" },
      data,
    };
    const resp = await this.network.send<SignalBindData, SignalBindResponseData>(env);
    return {
      inbox: typeof resp.data?.inbox === "string" ? resp.data.inbox : opts.inbox,
      activeGeneration: toNumber(resp.data?.activeGeneration),
      taskId: typeof resp.data?.taskId === "string" ? resp.data.taskId : opts.taskId,
    };
  }

  /** Reads the retained receipt for a message identity without creating state. */
  async receipt(opts: SignalReceiptOptions): Promise<SignalReceiptResult> {
    const data: SignalReceiptData = {
      inbox: opts.inbox,
      signal: opts.signal,
      messageId: opts.messageId,
    };
    const env: RequestEnvelope<SignalReceiptData> = {
      kind: "signal.receipt",
      head: { corrId: "", version: "" },
      data,
    };
    const resp = await this.network.send<SignalReceiptData, SignalReceiptResponseData>(env);
    const receipt = normalizeSignalReceipt(resp.data?.receipt);
    if (receipt === undefined) {
      throw new Error("signal.receipt returned a malformed receipt");
    }
    return {
      receipt,
      activeGeneration: toNumber(resp.data.activeGeneration),
    };
  }

  /** Marks the logical inbox terminal and compacts payloads immediately. */
  async close(opts: SignalCloseOptions): Promise<SignalCloseResult> {
    const data: SignalCloseData = { inbox: opts.inbox };
    const env: RequestEnvelope<SignalCloseData> = {
      kind: "signal.close",
      head: { corrId: "", version: "" },
      data,
    };
    const resp = await this.network.send<SignalCloseData, SignalCloseResponseData>(env);
    return {
      inbox: typeof resp.data?.inbox === "string" ? resp.data.inbox : opts.inbox,
      state: typeof resp.data?.state === "string" ? resp.data.state : "",
    };
  }
}
