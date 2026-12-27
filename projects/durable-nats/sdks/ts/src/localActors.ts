import { createHash, randomUUID } from "node:crypto";
import { isDeepStrictEqual } from "node:util";
import { KEY_ALIAS_HEADER } from "./protection.js";
import type {
  ActorAddress, ActorInspection, ActorInspectionEntry, ActorInstruction, ActorMessage, ActorRecord,
  ActorRequest, ObjectReceipt, Value,
} from "./wire.js";

interface Entry {
  record: ActorRecord;
  acceptedAt: number;
  lease?: { token: string; expiresAt: number; readThrough?: number };
  leaseExpirations?: number;
  instructions?: ActorInstruction<Value>[];
  accepted?: Record<string, string>;
  acknowledged?: number;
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

export function isProtectedValue(value: Value | undefined): boolean {
  return Object.hasOwn(value?.headers ?? {}, KEY_ALIAS_HEADER);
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
    first.leaseExpirations = (first.leaseExpirations ?? 0) + 1;
    endAttempt(first, true);
    if (first.record.status === "failed") inbox.pending.shift();
  }
  return inbox.pending[0];
}

function terminal(record: ActorRecord): boolean {
  return record.status === "succeeded" || record.status === "cancelled" || record.status === "failed";
}

function refresh(inboxes: Map<string, ActorInbox>, inbox: ActorInbox, now: number): Entry | undefined {
  const owner = head(inbox, now);
  if (!owner?.record.child) return owner;
  const { name, key, invocationId } = owner.record.child;
  const target = inboxes.get(JSON.stringify([name, key]));
  if (target) head(target, now);
  const child = target?.records.get(invocationId);
  if (child && terminal(child.record)) {
    owner.record.status = "queued";
    delete owner.record.child;
  }
  return owner;
}

function waitForChild(inboxes: Map<string, ActorInbox>, entry: Entry, child: ActorAddress, now: number): void {
  const address = JSON.stringify([child.name, child.key]);
  const inbox = inboxes.get(address);
  const target = inbox?.records.get(child.invocationId);
  if (!inbox || !target) fail(404, "invocation not found");
  head(inbox, now);
  if (terminal(target.record)) {
    entry.record.status = "queued";
  } else {
    // A child queued behind a suspended head depends on the head's child, too.
    const seen = new Set([JSON.stringify([entry.record.name, entry.record.key])]);
    let next: ActorAddress | undefined = child;
    while (next) {
      const key: string = JSON.stringify([next.name, next.key]);
      if (seen.has(key)) fail(409, "child_cycle");
      seen.add(key);
      next = inboxes.get(key)?.pending[0]?.record.child;
    }
    entry.record.child = child;
    entry.record.status = "suspended";
  }
  entry.continueAttempt = true;
  delete entry.resumeValue;
  delete entry.lease;
}

function enqueueInstruction(entry: Entry, request: Extract<ActorRequest, { action: "enqueueinstruction" }>): void {
  if (request.turnToken !== undefined && entry.lease?.token !== request.turnToken) fail(409, "turn_lost");
  const { instructionId, instruction } = request;
  const headers = Object.entries(instruction.headers ?? {}).sort(([a], [b]) => a < b ? -1 : a > b ? 1 : 0);
  const fingerprint = createHash("sha256").update(JSON.stringify([headers, instruction.data])).digest("hex");
  const id = JSON.stringify(instructionId);
  const existing = entry.accepted?.[id];
  if (existing !== undefined) {
    if (existing !== fingerprint) fail(409, "instruction_conflict");
    return;
  }
  if (terminal(entry.record)) fail(409, "invocation_finished");
  const instructions = entry.instructions ??= [];
  if (instructions.length >= 100) fail(409, "instruction_limit");
  const sequence = (entry.acknowledged ?? 0) + instructions.length + 1;
  if (sequence > 0xffffffff) fail(409, "sequence_exhausted");
  (entry.accepted ??= {})[id] = fingerprint;
  instructions.push({ sequence, instructionId, instruction: structuredClone(instruction) });
}

type CanAdmit = (address: string, protectedInput: boolean) => boolean;

function prepareMessages(
  inboxes: Map<string, ActorInbox>,
  messages: Map<string, ActorMessageIntent>,
  source: ActorAddress,
  batch: readonly ActorMessage[],
  canAdmit: CanAdmit,
): Map<string, ActorMessageIntent> {
  const intents = new Map<string, ActorMessageIntent>();
  const modes = new Map<string, boolean>();
  for (const { messageId, targetName, targetKey, payload } of batch) {
    const address = JSON.stringify([targetName, targetKey]);
    const target = inboxes.get(address)?.records.get(messageId)?.record;
    if (target && (target.method !== "message" || !isDeepStrictEqual(target.input, payload))) {
      fail(409, "recipient_conflict");
    }
    const old = messages.get(messageId) ?? intents.get(messageId);
    if (old) {
      if (old.sourceName !== source.name || old.sourceKey !== source.key ||
        old.targetName !== targetName || old.targetKey !== targetKey ||
        !isDeepStrictEqual(old.payload, payload)) fail(409, "message_conflict");
    } else {
      if (!target) {
        // A batch can create the first two entries for the same recipient.
        const mode = isProtectedValue(payload);
        if ((modes.has(address) && modes.get(address) !== mode) || !canAdmit(address, mode)) {
          fail(409, "state_protection_conflict");
        }
        modes.set(address, mode);
      }
      intents.set(messageId, {
        messageId, targetName, targetKey, payload: structuredClone(payload), delivered: false,
        sourceName: source.name, sourceKey: source.key,
      });
    }
  }
  return intents;
}

type Inspected = ActorInspection & { status: "inspected" };

function inspect(inbox: ActorInbox, request: Extract<ActorRequest, { action: "inspect" }>): Inspected {
  const { name, key, afterSequence = 0, limit = 50 } = request;
  const entries: ActorInspectionEntry[] = [];
  for (const entry of inbox.records.values()) {
    const { invocationId, method, sequence, status, attempt, maxAttempts, checkpointIndex, waitId, child } = entry.record;
    if (sequence <= afterSequence) continue;
    if (entries.length === limit) return { status: "inspected", name, key, entries, nextSequence: entries.at(-1)!.sequence };
    entries.push({
      invocationId, method, sequence, status, attempt, maxAttempts, checkpointIndex,
      pendingInstructions: entry.instructions?.length ?? 0, leaseExpirations: entry.leaseExpirations ?? 0,
      ...(waitId && { waitId }), ...(child && { child: { ...child } }),
    });
  }
  return { status: "inspected", name, key, entries };
}

export function actorBarrier(inbox: ActorInbox | undefined, now?: number) {
  const record = inbox && (now === undefined ? inbox.pending[0] : head(inbox, now))?.record;
  return { last: inbox?.records.size ?? 0, first: record?.sequence, protectedInput: isProtectedValue(record?.input) };
}

export function dispatchActorMessages(
  inboxes: Map<string, ActorInbox>,
  messages: Map<string, ActorMessageIntent>,
  now: number,
  canAdmit: CanAdmit,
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
    if (inbox.records.size >= 0xffffffff || !canAdmit(address, isProtectedValue(intent.payload))) continue;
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
  inspect: ["afterSequence", "limit"],
  get: [],
  cancel: [],
  submit: ["method", "input", "maxAttempts"],
  renew: ["turnToken", "leaseMs"],
  fail: ["turnToken", "retryable"],
  checkpoint: ["turnToken", "checkpointIndex", "state", "progress", "messages", "ackSteeringThrough"],
  complete: ["turnToken", "checkpointIndex", "state", "result", "messages", "ackSteeringThrough"],
  suspend: ["turnToken", "waitId"],
  resume: ["waitId", "value"],
  steer: ["turnToken", "instruction"],
  enqueueinstruction: ["turnToken", "instructionId", "instruction"],
  readsteering: ["turnToken"],
  waitchild: ["turnToken", "targetName", "targetKey", "childInvocationId"],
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
  const cursor = (n: number | undefined) => n === undefined || (Number.isInteger(n) && n >= 0 && n <= 0xffffffff);
  if (!id(request.name)) return false;
  if (request.action === "claim") {
    return !("key" in request || "invocationId" in request) && id(request.method) && lease(request.leaseMs);
  }
  if (!id(request.key)) return false;
  if (request.action === "inspect") {
    return !("invocationId" in request) && cursor(request.afterSequence) &&
      (request.limit === undefined || (Number.isInteger(request.limit) && request.limit >= 1 && request.limit <= 100));
  }
  if (!id(request.invocationId)) return false;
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
    case "enqueueinstruction": return (request.turnToken === undefined || id(request.turnToken)) &&
      id(request.instructionId) && payload(request.instruction);
    case "readsteering": return id(request.turnToken);
    case "waitchild": return id(request.turnToken) && id(request.targetName) && id(request.targetKey) && id(request.childInvocationId);
    case "send": return (request.turnToken === undefined || id(request.turnToken)) && id(request.messageId) && id(request.targetName) && id(request.targetKey) && payload(request.payload);
    case "renew": return id(request.turnToken) && lease(request.leaseMs);
    case "fail": return id(request.turnToken) && typeof request.retryable === "boolean";
    case "checkpoint":
    case "complete":
      return id(request.turnToken) && Number.isInteger(request.checkpointIndex) && request.checkpointIndex >= 0 &&
        request.checkpointIndex <= 0xffffffff && cursor(request.ackSteeringThrough) &&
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
  canAdmit: CanAdmit,
): ActorRecord | Inspected | { status: "idle" } {
  if (!valid(request)) fail(400, "invalid actor invocation");
  const { name } = request;
  if (request.action === "claim") {
    let selected: Entry | undefined;
    for (const [address, inbox] of inboxes) {
      const candidate = refresh(inboxes, inbox, now);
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

  const { key } = request;
  const address = JSON.stringify([name, key]);
  const inbox = inboxes.get(address) ?? { records: new Map<string, Entry>(), pending: [] as Entry[] };
  refresh(inboxes, inbox, now);
  if (request.action === "inspect") return inspect(inbox, request);
  const { invocationId } = request;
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
    if (!canAdmit(address, isProtectedValue(input))) fail(409, "state_protection_conflict");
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
      delete record.child;
    }
  } else if (request.action === "resume") {
    if (record.status !== "suspended" || record.child || request.waitId !== record.waitId) fail(409, "not_suspended");
    if (entry.resumeValue && request.value !== undefined) fail(409, "resume_pending");
    record.status = "queued";
    delete record.waitId;
    if (request.value !== undefined) entry.resumeValue = structuredClone(request.value);
    if (!inbox.pending.includes(entry)) inbox.pending.push(entry);
  } else if (request.action === "steer") {
    if (record.status === "succeeded" || record.status === "failed" || record.status === "cancelled") fail(409, "invocation_finished");
    if (request.turnToken !== undefined && (!entry.lease || entry.lease.token !== request.turnToken)) fail(409, "turn_lost");
    record.steering = structuredClone(request.instruction);
  } else if (request.action === "enqueueinstruction") {
    enqueueInstruction(entry, request);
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
    const intents = prepareMessages(inboxes, messages, record, [request], canAdmit);
    for (const [id, intent] of intents) messages.set(id, intent);
  } else if ("turnToken" in request) {
    if (!entry.lease || entry.lease.token !== request.turnToken) fail(409, "turn_lost");
    if (request.action === "waitchild") {
      waitForChild(inboxes, entry, {
        name: request.targetName, key: request.targetKey, invocationId: request.childInvocationId,
      }, now);
    } else if (request.action === "readsteering") {
      entry.lease.readThrough = entry.instructions?.at(-1)?.sequence ?? entry.acknowledged ?? 0;
      return structuredClone({ ...record, instructions: entry.instructions ?? [] });
    } else if (request.action === "renew") {
      entry.lease.expiresAt = now + request.leaseMs;
    } else if (request.action === "fail") {
      delete entry.resumeValue;
      endAttempt(entry, request.retryable);
    } else {
      if (!("checkpointIndex" in request) || record.checkpointIndex !== request.checkpointIndex) fail(409, "turn_lost");
      const current = objects.get(address);
      const mode = isProtectedValue(request.state);
      if (mode !== isProtectedValue(record.input) || (current && mode !== isProtectedValue(current.state))) {
        fail(409, "state_protection_conflict");
      }
      const ack = request.ackSteeringThrough;
      if (ack && (ack > (entry.lease.readThrough ?? 0) || ack < (entry.acknowledged ?? 0))) fail(409, "invalid_ack");
      const prefix = ack ? ack - (entry.acknowledged ?? 0) : 0;
      if (request.action === "complete" && prefix < (entry.instructions?.length ?? 0)) {
        if (ack === undefined) fail(409, "steering_pending");
        record.status = "queued";
        entry.continueAttempt = true;
        delete entry.lease;
        return structuredClone(record);
      }
      const version = (current?.version ?? 0) + 1;
      if (!Number.isSafeInteger(version)) fail(409, "version_exhausted");
      const intents = prepareMessages(inboxes, messages, record, request.messages ?? [], canAdmit);
      if (request.action === "checkpoint" && record.checkpointIndex === 0xffffffff) fail(409, "checkpoint_exhausted");
      for (const [id, intent] of intents) messages.set(id, intent);
      if (ack) {
        entry.acknowledged = ack;
        entry.instructions?.splice(0, prefix);
      }
      if (request.action === "checkpoint") {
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
