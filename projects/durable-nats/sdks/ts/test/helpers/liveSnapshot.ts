import { createHash } from "node:crypto";
import { connect as natsConnect, type NodeConnectionOptions } from "@nats-io/transport-node";
import { z } from "zod";

export const ENGINE_STREAM = "WORKFLOW";
export const ENGINE_KV_STREAM = "KV_WORKFLOW_STATE";
export const ENGINE_STREAM_NAMES: ReadonlySet<string> = new Set([
  ENGINE_STREAM,
  ENGINE_KV_STREAM,
]);
export const ENGINE_CONSUMER_PREFIX = "workflow-consumer-";
export const ENGINE_SUBJECT_PREFIXES = ["workflow.requests.", "workflow.timeouts."] as const;

export const SNAPSHOT_LIMITS = {
  streams: 500,
  consumersPerStream: 500,
  messagesPerStream: 10_000,
  totalMessages: 20_000,
  reportedResources: 50,
} as const;

const STATE_FIELDS = [
  "messages",
  "bytes",
  "first_seq",
  "last_seq",
  "consumer_count",
  "num_subjects",
  "num_deleted",
] as const;

export type Credentials = {
  user?: string;
  password?: string;
  token?: string;
};

export type NatsLike = {
  request(
    subject: string,
    payload?: string | Uint8Array,
    options?: { timeout?: number },
  ): Promise<{ data: Uint8Array }>;
  close(): Promise<void>;
};

export type StreamSnapshot = {
  config: Record<string, unknown>;
  state: Record<string, unknown>;
  consumers: Record<string, Record<string, unknown>>;
  messages: unknown[];
};

export type AccountSnapshot = {
  streams: Record<string, StreamSnapshot>;
};

export type ExistingRunResources = {
  before_streams?: string[] | undefined;
  before_consumers?: Record<string, string[]> | undefined;
  before_digest?: string | undefined;
};

export class LiveIsolationError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "LiveIsolationError";
  }
}

const apiRecord = z.record(z.string(), z.unknown());
const streamNamesResponse = z
  .object({
    streams: z.array(z.string()).optional(),
    total: z.number().int().nonnegative().optional(),
  })
  .passthrough();
const consumerNamesResponse = z
  .object({
    consumers: z.array(z.string()).optional(),
    total: z.number().int().nonnegative().optional(),
  })
  .passthrough();
const infoResponse = z
  .object({
    config: apiRecord.optional(),
    state: apiRecord.optional(),
  })
  .passthrough();
const messageResponse = z
  .object({
    message: z.unknown().optional(),
  })
  .passthrough();

function hasError(response: Record<string, unknown>): boolean {
  return response["error"] !== undefined && response["error"] !== null;
}

function numberField(record: Record<string, unknown>, key: string): number {
  const value = record[key];
  return typeof value === "number" && Number.isFinite(value) ? value : 0;
}

export async function connectNats(
  url: string,
  credentials: Credentials | undefined,
): Promise<NatsLike> {
  const options: NodeConnectionOptions = {
    servers: [url],
    timeout: 3_000,
    reconnect: false,
    maxReconnectAttempts: 0,
  };
  if (credentials?.token !== undefined) options.token = credentials.token;
  if (credentials?.user !== undefined) {
    options.user = credentials.user;
    if (credentials.password !== undefined) options.pass = credentials.password;
  }
  return (await natsConnect(options)) as unknown as NatsLike;
}

export async function requestJson(
  nc: NatsLike,
  subject: string,
  payload: Record<string, unknown> = {},
): Promise<Record<string, unknown>> {
  const reply = await nc.request(subject, JSON.stringify(payload), { timeout: 5_000 });
  const decoded: unknown = JSON.parse(new TextDecoder().decode(reply.data));
  return apiRecord.parse(decoded);
}

export async function listStreams(nc: NatsLike): Promise<string[]> {
  const names: string[] = [];
  let offset = 0;
  while (true) {
    const response = streamNamesResponse.parse(
      await requestJson(nc, "$JS.API.STREAM.NAMES", offset === 0 ? {} : { offset }),
    );
    if (hasError(response)) throw new LiveIsolationError("broker stream inventory failed");
    const total = response.total ?? names.length;
    if (total > SNAPSHOT_LIMITS.streams) {
      throw new LiveIsolationError(
        `broker state too large to snapshot: ${total} streams exceeds ${SNAPSHOT_LIMITS.streams}`,
      );
    }
    const batch = response.streams ?? [];
    names.push(...batch);
    if (names.length > SNAPSHOT_LIMITS.streams) {
      throw new LiveIsolationError(
        `broker state too large to snapshot: more than ${SNAPSHOT_LIMITS.streams} streams`,
      );
    }
    if (names.length >= total || batch.length === 0) return [...names].sort();
    offset = names.length;
  }
}

export async function listConsumers(nc: NatsLike, stream: string): Promise<string[]> {
  const response = consumerNamesResponse.parse(
    await requestJson(nc, `$JS.API.CONSUMER.NAMES.${stream}`, {}),
  );
  if (hasError(response)) throw new LiveIsolationError("broker consumer inventory failed");
  const total = response.total ?? response.consumers?.length ?? 0;
  if (total > SNAPSHOT_LIMITS.consumersPerStream) {
    throw new LiveIsolationError(
      `broker state too large to snapshot: ${total} consumers on ${stream} exceeds ${SNAPSHOT_LIMITS.consumersPerStream}`,
    );
  }
  const consumers = response.consumers ?? [];
  if (consumers.length > SNAPSHOT_LIMITS.consumersPerStream) {
    throw new LiveIsolationError(
      `broker state too large to snapshot: more than ${SNAPSHOT_LIMITS.consumersPerStream} consumers on ${stream}`,
    );
  }
  return [...consumers].sort();
}

export async function readMessages(
  nc: NatsLike,
  stream: string,
  state: Record<string, unknown>,
  budget: number,
): Promise<unknown[]> {
  const count = numberField(state, "messages");
  if (count === 0) return [];
  const first = numberField(state, "first_seq");
  const last = numberField(state, "last_seq");
  const range = last - first + 1;
  if (last < first || range > SNAPSHOT_LIMITS.messagesPerStream || range > budget) {
    throw new LiveIsolationError(
      `broker state too large to snapshot: ${Math.max(range, count)} messages on ${stream} exceeds the snapshot bound`,
    );
  }
  const messages: unknown[] = [];
  for (let sequence = first; sequence <= last; sequence++) {
    const response = messageResponse.parse(
      await requestJson(nc, `$JS.API.STREAM.MSG.GET.${stream}`, { seq: sequence }),
    );
    if (hasError(response)) continue;
    if (response.message !== undefined) messages.push(response.message);
  }
  return messages;
}

export async function snapshotAccount(nc: NatsLike): Promise<AccountSnapshot> {
  const streams: Record<string, StreamSnapshot> = {};
  let messageBudget = SNAPSHOT_LIMITS.totalMessages;
  for (const name of await listStreams(nc)) {
    const info = infoResponse.parse(await requestJson(nc, `$JS.API.STREAM.INFO.${name}`, {}));
    if (hasError(info)) throw new LiveIsolationError("broker stream inspection failed");
    const config = info.config ?? {};
    const state = info.state ?? {};
    const consumers: Record<string, Record<string, unknown>> = {};
    for (const consumer of await listConsumers(nc, name)) {
      const consumerInfo = infoResponse.parse(
        await requestJson(nc, `$JS.API.CONSUMER.INFO.${name}.${consumer}`, {}),
      );
      if (hasError(consumerInfo)) {
        throw new LiveIsolationError("broker consumer inspection failed");
      }
      consumers[consumer] = consumerInfo.config ?? {};
    }
    const messages = await readMessages(nc, name, state, messageBudget);
    messageBudget -= messages.length;
    const pickedState: Record<string, unknown> = {};
    for (const field of STATE_FIELDS) pickedState[field] = state[field];
    streams[name] = { config, state: pickedState, consumers, messages };
  }
  return { streams };
}

function subjectsOf(stream: StreamSnapshot): string[] {
  const subjects = stream.config["subjects"];
  if (!Array.isArray(subjects)) return [];
  return subjects.filter((subject): subject is string => typeof subject === "string");
}

export function engineResources(snapshot: AccountSnapshot): string[] {
  const found: string[] = [];
  let omitted = 0;
  const add = (entry: string): void => {
    if (found.length < SNAPSHOT_LIMITS.reportedResources) found.push(entry);
    else omitted++;
  };
  for (const [name, stream] of Object.entries(snapshot.streams)) {
    if (ENGINE_STREAM_NAMES.has(name)) add(`stream ${name}`);
    if (
      subjectsOf(stream).some((subject) =>
        ENGINE_SUBJECT_PREFIXES.some((prefix) => subject.startsWith(prefix)),
      )
    ) {
      add(`subjects on stream ${name}`);
    }
    for (const consumer of Object.keys(stream.consumers)) {
      if (consumer.startsWith(ENGINE_CONSUMER_PREFIX)) {
        add(`consumer ${consumer} on stream ${name}`);
      }
    }
  }
  if (omitted > 0) found.push(`and ${omitted} more engine resources`);
  return found;
}

export function snapshotDiff(before: AccountSnapshot, after: AccountSnapshot): string {
  const beforeNames = new Set(Object.keys(before.streams));
  const afterNames = new Set(Object.keys(after.streams));
  const parts: string[] = [];
  const added = [...afterNames].filter((name) => !beforeNames.has(name)).sort();
  const removed = [...beforeNames].filter((name) => !afterNames.has(name)).sort();
  if (added.length > 0 || removed.length > 0) {
    parts.push(`streams added=${added.join(",")} removed=${removed.join(",")}`);
  }
  for (const name of [...beforeNames].filter((entry) => afterNames.has(entry)).sort()) {
    const beforeStream = before.streams[name];
    const afterStream = after.streams[name];
    if (beforeStream === undefined || afterStream === undefined) continue;
    if (!isDeepStrictEqual(beforeStream, afterStream)) parts.push(`stream ${name} changed`);
  }
  return parts.join("; ") || "unknown change";
}

function isDeepStrictEqual(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (typeof a !== typeof b) return false;
  if (a === null || b === null) return false;
  if (Array.isArray(a) || Array.isArray(b)) {
    if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false;
    return a.every((value, index) => isDeepStrictEqual(value, b[index]));
  }
  if (typeof a === "object") {
    const aRecord = a as Record<string, unknown>;
    const bRecord = b as Record<string, unknown>;
    const aKeys = Object.keys(aRecord).sort();
    const bKeys = Object.keys(bRecord).sort();
    if (!isDeepStrictEqual(aKeys, bKeys)) return false;
    return aKeys.every((key) => isDeepStrictEqual(aRecord[key], bRecord[key]));
  }
  return false;
}

export async function deleteStream(nc: NatsLike, name: string): Promise<void> {
  const response = await requestJson(nc, `$JS.API.STREAM.DELETE.${name}`, {});
  if (hasError(response) && response["success"] !== true) {
    throw new LiveIsolationError(`failed to remove run-created stream ${name}`);
  }
}

async function deleteConsumer(
  nc: NatsLike,
  stream: string,
  consumer: string,
): Promise<void> {
  const response = await requestJson(
    nc,
    `$JS.API.CONSUMER.DELETE.${stream}.${consumer}`,
    {},
  );
  if (hasError(response) && response["success"] !== true) {
    throw new LiveIsolationError(`failed to remove run-created consumer ${consumer}`);
  }
}

export async function cleanupExistingState(
  before: AccountSnapshot,
  url: string,
  credentials: Credentials | undefined,
  connect: (url: string, credentials: Credentials | undefined) => Promise<NatsLike> = connectNats,
): Promise<string[]> {
  const nc = await connect(url, credentials);
  try {
    const after = await snapshotAccount(nc);
    const createdStreams = Object.keys(after.streams)
      .filter(
        (name) => before.streams[name] === undefined && ENGINE_STREAM_NAMES.has(name),
      )
      .sort();
    for (const name of createdStreams) await deleteStream(nc, name);
    for (const name of Object.keys(before.streams).sort()) {
      const afterStream = after.streams[name];
      if (afterStream === undefined) continue;
      const beforeConsumers = new Set(Object.keys(before.streams[name]?.consumers ?? {}));
      for (const consumer of Object.keys(afterStream.consumers).sort()) {
        if (consumer.startsWith(ENGINE_CONSUMER_PREFIX) && !beforeConsumers.has(consumer)) {
          await deleteConsumer(nc, name, consumer);
        }
      }
    }
    const final = await snapshotAccount(nc);
    if (!isDeepStrictEqual(final, before)) {
      throw new LiveIsolationError(
        `existing broker state changed during the run: ${snapshotDiff(before, final)}`,
      );
    }
    return createdStreams;
  } finally {
    await nc.close();
  }
}

export async function cleanupExistingRecord(
  record: ExistingRunResources,
  url: string,
  credentials: Credentials | undefined,
  connect: (url: string, credentials: Credentials | undefined) => Promise<NatsLike> = connectNats,
): Promise<void> {
  if (record.before_streams === undefined) return;
  const beforeStreams = new Set(record.before_streams);
  const beforeConsumers = record.before_consumers ?? {};
  const nc = await connect(url, credentials);
  try {
    const current = await listStreams(nc);
    for (const name of current) {
      if (!beforeStreams.has(name) && ENGINE_STREAM_NAMES.has(name)) {
        await deleteStream(nc, name);
      }
    }
    for (const name of [...beforeStreams].sort()) {
      if (!current.includes(name)) continue;
      const keep = new Set(beforeConsumers[name] ?? []);
      for (const consumer of await listConsumers(nc, name)) {
        if (consumer.startsWith(ENGINE_CONSUMER_PREFIX) && !keep.has(consumer)) {
          await deleteConsumer(nc, name, consumer);
        }
      }
    }
    if (record.before_digest !== undefined) {
      const final = await snapshotAccount(nc);
      if (snapshotDigest(final) !== record.before_digest) {
        throw new LiveIsolationError(
          "existing broker state changed during the run: account snapshot differs",
        );
      }
    }
  } finally {
    await nc.close();
  }
}

function canonical(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(canonical);
  if (value !== null && typeof value === "object") {
    const record = value as Record<string, unknown>;
    return Object.fromEntries(
      Object.keys(record)
        .sort()
        .map((key) => [key, canonical(record[key])]),
    );
  }
  return value;
}

export function snapshotDigest(snapshot: AccountSnapshot): string {
  return createHash("sha256")
    .update(JSON.stringify(canonical(snapshot)))
    .digest("hex");
}
