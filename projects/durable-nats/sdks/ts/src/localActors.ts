import { randomUUID } from "node:crypto";
import { isDeepStrictEqual } from "node:util";
import type { ActorMessage, ActorRecord, ActorRequest, ObjectReceipt, Value } from "./wire.js";

interface Entry {
  record: ActorRecord;
  acceptedAt: number;
  lease?: { token: string; expiresAt: number };
  continueAttempt?: boolean;
  resumeValue?: Value;
}

export interface ActorInbox {
  records: Map<string, Entry>;
  pending: Entry[];
}

interface LocalObject {
  readonly version: number;
  readonly state: Value;
  readonly receipts: Record<string, ObjectReceipt>;
}

export interface ActorMessageIntent {
  readonly messageId: string;
  readonly sourceName: string;
  readonly sourceKey: string;
  readonly targetName: string;
  readonly targetKey: string;
  readonly payload: Value;
  readonly delivered?: boolean;
}

function fail(status: number, message: string): never {
  throw Object.assign(new Error(message), { status });
}

function endAttempt(entry: Entry, retryable: boolean): void {
  delete entry.lease;
  const { record } = entry;
  record.status = retryable && record.attempt < record.maxAttempts ? "queued" : "failed";
  if (record.status === "failed") delete entry.resumeValue;
}

function head(inbox: ActorInbox, now: number): Entry | undefined {
  const first = inbox.pending[0];
  if (first?.lease && first.lease.expiresAt <= now) {
    endAttempt(first, true);
    if (first.record.status === "failed") inbox.pending.shift();
  }
  return inbox.pending[0];
}

export function actorBarrier(inbox: ActorInbox | undefined, now: number) {
  return { last: inbox?.records.size ?? 0, first: inbox && head(inbox, now)?.record.sequence };
}

export function dispatchActorMessages(
  inboxes: Map<string, ActorInbox>,
  messages: Map<string, ActorMessageIntent>,
  now: number,
): number {
  let delivered = 0;
  const pending = [...messages.values()]
    .filter(message => message.delivered !== true)
    .sort((left, right) => left.messageId.localeCompare(right.messageId));
  for (const intent of pending) {
    const address = JSON.stringify([intent.targetName, intent.targetKey]);
    const inbox: ActorInbox = inboxes.get(address) ?? {
      records: new Map<string, Entry>(),
      pending: [],
    };
    head(inbox, now);
    const existing = inbox.records.get(intent.messageId);
    if (existing) {
      if (existing.record.method === "message" && isDeepStrictEqual(existing.record.input, intent.payload)) {
        messages.set(intent.messageId, { ...intent, delivered: true });
        delivered++;
      }
      continue;
    }
    if (inbox.records.size >= 0xffffffff) continue;
    const record: ActorRecord = {
      name: intent.targetName,
      key: intent.targetKey,
      invocationId: intent.messageId,
      method: "message",
      input: structuredClone(intent.payload),
      maxAttempts: 3,
      sequence: inbox.records.size + 1,
      status: "queued",
      attempt: 0,
      checkpointIndex: 0,
    };
    const entry = { record, acceptedAt: now };
    inbox.records.set(intent.messageId, entry);
    inbox.pending.push(entry);
    inboxes.set(address, inbox);
    messages.set(intent.messageId, { ...intent, delivered: true });
    delivered++;
  }
  return delivered;
}

const actionFields: Record<ActorRequest["action"], string[]> = {
  claim: ["method", "leaseMs"],
  get: [],
  cancel: [],
  submit: ["method", "input", "maxAttempts"],
  renew: ["turnToken", "leaseMs"],
  fail: ["turnToken", "retryable"],
  checkpoint: ["turnToken", "checkpointIndex", "state", "progress", "messages"],
  complete: ["turnToken", "checkpointIndex", "state", "result", "messages"],
  suspend: ["turnToken", "waitId"],
  resume: ["waitId", "value"],
  steer: ["turnToken", "instruction"],
  send: ["turnToken", "messageId", "targetName", "targetKey", "payload"],
};

function valid(request: ActorRequest): boolean {
  if (!request || !Object.hasOwn(actionFields, request.action)) return false;
  const base = request.action === "claim" ? ["action", "name"] : ["action", "name", "key", "invocationId"];
  if (Object.keys(request).some(k => !base.includes(k) && !actionFields[request.action].includes(k))) return false;
  const id = (s: string | undefined) => typeof s === "string" && !!s && !s.includes("\0");
  const payload = (value: Value) => id(value?.data);
  const messages = (items: ActorMessage[] | undefined) => items === undefined || (
    Array.isArray(items) && items.every(item => id(item.messageId) && id(item.targetName) && id(item.targetKey) && payload(item.payload))
  );
  const lease = (ms: number) => Number.isInteger(ms) && ms >= 1000 && ms <= 300000;
  if (!id(request.name)) return false;
  if (request.action === "claim") {
    return !("key" in request || "invocationId" in request) && id(request.method) && lease(request.leaseMs);
  }
  if (!id(request.key) || !id(request.invocationId)) return false;
  switch (request.action) {
    case "submit": {
      const max = request.maxAttempts ?? 3;
      return id(request.method) && payload(request.input) && Number.isInteger(max) && max >= 1 && max <= 100;
    }
    case "get":
    case "cancel": return true;
    case "suspend": return (request.turnToken === undefined || id(request.turnToken)) && id(request.waitId);
    case "resume": return (request.waitId === undefined || id(request.waitId)) &&
      (request.value === undefined || payload(request.value));
    case "steer": return (request.turnToken === undefined || id(request.turnToken)) && payload(request.instruction);
    case "send": return (request.turnToken === undefined || id(request.turnToken)) && id(request.messageId) && id(request.targetName) && id(request.targetKey) && payload(request.payload);
    case "renew": return id(request.turnToken) && lease(request.leaseMs);
    case "fail": return id(request.turnToken) && typeof request.retryable === "boolean";
    case "checkpoint":
    case "complete":
      return id(request.turnToken) && Number.isInteger(request.checkpointIndex) && request.checkpointIndex >= 0 &&
        request.checkpointIndex <= 0xffffffff &&
        payload(request.state) && payload(request.action === "complete" ? request.result : request.progress) && messages(request.messages);
    default: return false;
  }
}

export function localActor(
  inboxes: Map<string, ActorInbox>,
  objects: Map<string, LocalObject>,
  messages: Map<string, ActorMessageIntent>,
  now: number,
  request: ActorRequest,
  blocked: (address: string, sequence: number) => boolean,
): ActorRecord | { status: "idle" } {
  if (!valid(request)) fail(400, "invalid actor invocation");
  const { name } = request;
  if (request.action === "claim") {
    let selected: Entry | undefined;
    for (const [address, inbox] of inboxes) {
      const candidate = head(inbox, now);
      if (!candidate) continue;
      const { record, acceptedAt } = candidate;
      if (record.name !== name || record.status !== "queued" || record.method !== request.method ||
        blocked(address, record.sequence)) continue;
      if (!selected || acceptedAt < selected.acceptedAt ||
        (acceptedAt === selected.acceptedAt && record.key < selected.record.key)) selected = candidate;
    }
    if (!selected) return { status: "idle" };
    const { record } = selected;
    const state = objects.get(JSON.stringify([name, record.key]))?.state;
    const turnToken = randomUUID();
    selected.lease = { token: turnToken, expiresAt: now + request.leaseMs };
    record.status = "running";
    if (!selected.continueAttempt) record.attempt++;
    delete selected.continueAttempt;
    const reply = structuredClone({
      ...record, turnToken, ...(state && { state }),
      ...(selected.resumeValue && { resumeValue: selected.resumeValue }),
    });
    delete record.steering;
    return reply;
  }

  const { key, invocationId } = request;
  const address = JSON.stringify([name, key]);
  const inbox = inboxes.get(address) ?? { records: new Map<string, Entry>(), pending: [] as Entry[] };
  head(inbox, now);
  const entry = inbox.records.get(invocationId);
  if (request.action === "submit") {
    const { method, maxAttempts = 3 } = request;
    const input = structuredClone(request.input);
    if (input.headers && !Object.keys(input.headers).length) delete input.headers;
    if (entry) {
      const old = entry.record;
      if (old.method !== method || old.maxAttempts !== maxAttempts || !isDeepStrictEqual(input, old.input)) {
        fail(409, "invocation_conflict");
      }
      return structuredClone(old);
    }
    if (inbox.records.size >= 0xffffffff) fail(409, "sequence_exhausted");
    const record: ActorRecord = {
      name, key, invocationId, method, input, maxAttempts,
      sequence: inbox.records.size + 1, status: "queued", attempt: 0, checkpointIndex: 0,
    };
    const item = { record, acceptedAt: now };
    inbox.records.set(invocationId, item);
    inbox.pending.push(item);
    inboxes.set(address, inbox);
    return structuredClone(record);
  }
  if (!entry) fail(404, "invocation not found");
  const { record } = entry;
  if (request.action === "get") return structuredClone(record);
  if (request.action === "cancel") {
    if (record.status === "queued" || record.status === "running" || record.status === "suspended") {
      record.status = "cancelled";
      delete entry.resumeValue;
      delete entry.continueAttempt;
      delete record.waitId;
    }
  } else if (request.action === "resume") {
    if (record.status !== "suspended" || request.waitId !== record.waitId) fail(409, "not_suspended");
    if (entry.resumeValue && request.value !== undefined) fail(409, "resume_pending");
    record.status = "queued";
    delete record.waitId;
    if (request.value !== undefined) entry.resumeValue = structuredClone(request.value);
    if (!inbox.pending.includes(entry)) inbox.pending.push(entry);
  } else if (request.action === "steer") {
    if (record.status === "succeeded" || record.status === "failed" || record.status === "cancelled") fail(409, "invocation_finished");
    if (request.turnToken !== undefined && (!entry.lease || entry.lease.token !== request.turnToken)) fail(409, "turn_lost");
    record.steering = structuredClone(request.instruction);
  } else if (request.action === "suspend") {
    const owned = request.turnToken === undefined
      ? record.status === "queued"
      : record.status === "running" && entry.lease?.token === request.turnToken;
    if (!owned) fail(409, "turn_lost");
    if (request.turnToken !== undefined) {
      entry.continueAttempt = true;
      delete entry.resumeValue;
    }
    record.status = "suspended";
    record.waitId = request.waitId;
    delete entry.lease;
  } else if (request.action === "send") {
    if (request.turnToken !== undefined && (!entry.lease || entry.lease.token !== request.turnToken)) fail(409, "turn_lost");
    const intent: ActorMessageIntent = {
      messageId: request.messageId,
      sourceName: name,
      sourceKey: key,
      targetName: request.targetName,
      targetKey: request.targetKey,
      payload: structuredClone(request.payload),
      delivered: false,
    };
    const old = messages.get(request.messageId);
    if (old && (old.targetName !== intent.targetName || old.targetKey !== intent.targetKey ||
      !isDeepStrictEqual(old.payload, intent.payload))) fail(409, "message_conflict");
    if (!old) messages.set(request.messageId, intent);
  } else if ("turnToken" in request) {
    if (!entry.lease || entry.lease.token !== request.turnToken) fail(409, "turn_lost");
    if (request.action === "renew") {
      entry.lease.expiresAt = now + request.leaseMs;
    } else if (request.action === "fail") {
      delete entry.resumeValue;
      endAttempt(entry, request.retryable);
    } else {
      if (!("checkpointIndex" in request) || record.checkpointIndex !== request.checkpointIndex) fail(409, "turn_lost");
      const current = objects.get(address);
      const version = (current?.version ?? 0) + 1;
      if (!Number.isSafeInteger(version)) fail(409, "version_exhausted");
      const intents: ActorMessageIntent[] = [];
      for (const message of request.messages ?? []) {
        const intent: ActorMessageIntent = {
          messageId: message.messageId,
          sourceName: name,
          sourceKey: key,
          targetName: message.targetName,
          targetKey: message.targetKey,
          payload: structuredClone(message.payload),
          delivered: false,
        };
        const old = messages.get(message.messageId);
        if (old && (old.targetName !== intent.targetName || old.targetKey !== intent.targetKey ||
          !isDeepStrictEqual(old.payload, intent.payload))) fail(409, "message_conflict");
        if (!old) intents.push(intent);
      }
      for (const intent of intents) messages.set(intent.messageId, intent);
      if (request.action === "checkpoint") {
        if (record.checkpointIndex === 0xffffffff) fail(409, "checkpoint_exhausted");
        record.progress = structuredClone(request.progress);
        record.checkpointIndex++;
      } else {
        record.result = structuredClone(request.result);
        record.status = "succeeded";
      }
      delete entry.resumeValue;
      objects.set(address, { state: structuredClone(request.state), version, receipts: current?.receipts ?? {} });
    }
  }
  if (record.status !== "running" && record.status !== "queued" && record.status !== "suspended") {
    delete entry.lease;
    inbox.pending = inbox.pending.filter(item => item !== entry);
  }
  return structuredClone(record);
}
