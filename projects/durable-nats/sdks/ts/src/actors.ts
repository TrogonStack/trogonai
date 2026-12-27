import { setTimeout as delay } from "node:timers/promises";
import {
  defaultCodec,
  isProtectedCodec,
  JsonBase64Codec,
  decodeWithCodec,
  encodeWithCodec,
  type Codec,
  type CodecContext,
} from "./codec.js";
import { isNotFound } from "./errors.js";
import { canonicalEncode } from "./protection.js";
import type { Network } from "./network.js";
import { decodeObject, encodeObject, objectConflict, validateIdentifier } from "./objects.js";
import { ObjectTurnLostError, TurnLease } from "./objectTurn.js";
import { isActorReply, isRecord } from "./reply.js";
import type { ActorAddress, ActorInspection, ActorInstruction, ActorMessage, ActorRecord, ActorRequest, Value } from "./wire.js";

export interface ActorInvocation extends Omit<ActorRecord, "input" | "progress" | "result" | "turnToken" | "state" | "steering" | "resumeValue" | "instructions"> {
  input: unknown;
  progress?: unknown;
  result?: unknown;
  steering?: unknown;
  resumeValue?: unknown;
  waitId?: string;
}

export interface ActorSubmitOptions {
  invocationId: string;
  maxAttempts?: number;
}

export interface ActorWorkflowStartOptions {
  workflowId: string;
  functionName: string;
  args?: unknown[];
  version?: string;
}

export interface ActorWorkflowHandle {
  readonly id: string;
}

export interface ActorMessageInput {
  messageId: string;
  targetName: string;
  targetKey: string;
  payload: unknown;
}

export interface ActorWorkerOptions {
  leaseMs?: number;
  pollMs?: number;
  workflowTarget?: string;
  /** Internal workflow root restriction inherited from Client.forWorkflow. */
  workflowRoot?: string;
}

export interface ActorContext<S> {
  readonly key: string;
  readonly invocationId: string;
  readonly attempt: number;
  readonly signal: AbortSignal;
  state: S;
  readonly progress: unknown;
  readonly checkpointIndex: number;
  readonly steering: unknown;
  readonly resumeValue: unknown;
  /** Publish the current state and progress together. Await before continuing. */
  checkpoint(progress: unknown, options?: { messages?: readonly ActorMessageInput[] }): Promise<void>;
  suspend(waitId: string): Promise<never>;
  steer(instruction: unknown, options?: { instructionId: string }): Promise<void>;
  /** Read new instructions in order. The next checkpoint or completion acknowledges them. */
  readSteering(): Promise<readonly ActorInstruction[]>;
  send(options: { messageId: string; targetName: string; targetKey: string; payload: unknown }): Promise<void>;
  callActor(options: { targetName: string; targetKey: string; method: string; input: unknown; childInvocationId: string }): Promise<ActorInvocation>;
  /** Return the terminal child or yield this turn. Re-enter with the same child ID after wake. */
  waitForChild(child: ActorAddress): Promise<ActorInvocation>;
  callWorkflow(options: ActorWorkflowStartOptions): Promise<ActorWorkflowHandle>;
}

export class ActorTerminalError extends Error {
  override name = "ActorTerminalError";
}

export class ActorSuspended extends Error {
  override name = "ActorSuspended";
  constructor(readonly waitId: string) { super(`Actor invocation suspended on ${waitId}`); }
}

class WaitingForChild extends Error {}

export class ActorConflictError extends Error {
  override name = "ActorConflictError";
  readonly status = 409;
  readonly code = "invocation_conflict";
  constructor() { super("Invocation ID already used for another request"); }
}

// Sort UTF-8 keys explicitly, including numeric-looking names that JSON.stringify reorders.
function sortedJson(value: unknown): string {
  if (Array.isArray(value)) return "[" + value.map(sortedJson).join(",") + "]";
  if (!isRecord(value)) return JSON.stringify(value);
  const keys = Object.keys(value).sort((a, b) => Buffer.compare(Buffer.from(a), Buffer.from(b)));
  return "{" + keys.map(k => JSON.stringify(k) + ":" + sortedJson(value[k])).join(",") + "}";
}

function actorStateId(name: string, key: string): string {
  if (!name.includes("/") && !key.includes("/")) return `actor/${name}/${key}`;
  const escape = (part: string) => part.replaceAll("%", "%25").replaceAll("/", "%2F");
  return `actor-v2/${escape(name)}/${escape(key)}`;
}

async function stablePayload(codec: Codec, value: unknown, context: CodecContext): Promise<Value> {
  const payload = isProtectedCodec(codec)
    ? await encodeWithCodec(codec, value, context)
    : encodeObject(codec, value);
  if (Object.getPrototypeOf(codec) === JsonBase64Codec.prototype) {
    payload.data = Buffer.from(sortedJson(value)).toString("base64url");
  }
  return payload;
}

async function decodeActorValue(codec: Codec, value: Value, promiseId: string, field: "param" | "value"):
  Promise<unknown> {
  return isProtectedCodec(codec)
    ? decodeWithCodec(codec, value, { promiseId, field })
    : decodeObject(codec, value);
}

async function invocation(codec: Codec, record: ActorRecord): Promise<ActorInvocation> {
  const { name, key, invocationId, method, sequence, attempt, maxAttempts, checkpointIndex, status } = record;
  return {
    name, key, invocationId, method, sequence, attempt, maxAttempts, checkpointIndex, status,
    input: await decodeActorValue(codec, record.input, invocationId, "param"),
    ...(record.progress && { progress: await decodeActorValue(codec, record.progress, invocationId, "value") }),
    ...(record.result && { result: await decodeActorValue(codec, record.result, invocationId, "value") }),
    ...(record.steering && { steering: await decodeActorValue(codec, record.steering, invocationId, "value") }),
    ...(record.resumeValue && { resumeValue: await decodeActorValue(codec, record.resumeValue, invocationId, "value") }),
    ...(record.waitId && { waitId: record.waitId }),
    ...(record.child && { child: record.child }),
  };
}

async function sameInput(codec: Codec, id: string, left: Value, right: Value) {
  if (!isProtectedCodec(codec)) return left.data === right.data;
  const input = async (value: Value) => canonicalEncode(await decodeActorValue(codec, value, id, "param"));
  return Buffer.compare(await input(left), await input(right)) === 0;
}

async function encodeMessage(codec: Codec, message: ActorMessageInput): Promise<ActorMessage> {
  const { messageId, targetName, targetKey, payload } = message;
  validateIdentifier(messageId, "messageId");
  validateIdentifier(targetName, "targetName");
  validateIdentifier(targetKey, "targetKey");
  return {
    messageId, targetName, targetKey,
    // Clear message retries must match the bytes persisted before protection.
    payload: isProtectedCodec(codec)
      ? await encodeWithCodec(codec, payload, { promiseId: messageId, field: "param" })
      : encodeObject(codec, payload),
  };
}

function encodeMessages(codec: Codec, messages: readonly ActorMessageInput[]) {
  // Seal each distinct message once. Two fresh envelopes for the same batch
  // entry would otherwise conflict before any recipient has been committed.
  const first = new Map<string, ActorMessageInput>();
  return Promise.all(messages.filter(message => {
    if (!isProtectedCodec(codec)) return true;
    const prior = first.get(message.messageId);
    if (!prior) first.set(message.messageId, message);
    return !prior || prior.targetName !== message.targetName || prior.targetKey !== message.targetKey ||
      Buffer.compare(canonicalEncode(prior.payload), canonicalEncode(message.payload)) !== 0;
  }).map(message => encodeMessage(codec, message)));
}

// The engine commits a sender intent and recipient input together. Only retry
// a definite conflict, using the original envelope so it rechecks both ends.
async function recoverMessage(network: Network, codec: Codec, message: ActorMessage): Promise<ActorMessage> {
  const { messageId, targetName, targetKey } = message;
  try {
    const target = await request(network, codec, {
      action: "get", name: targetName, key: targetKey, invocationId: messageId,
    });
    if (target.method === "message" && await sameInput(codec, messageId, target.input, message.payload)) {
      return { ...message, payload: target.input };
    }
  } catch (error) {
    if (!isNotFound(error)) throw error;
  }
  return message;
}

type Claim = Extract<ActorRequest, { action: "claim" }>;
type Inspect = Extract<ActorRequest, { action: "inspect" }>;
type Inspected = ActorInspection & { status: "inspected" };
type Grant = ActorRecord & { turnToken: string };

function request(network: Network, codec: Codec, data: Claim, signal?: AbortSignal): Promise<Grant | undefined>;
function request(network: Network, codec: Codec, data: Inspect): Promise<Inspected>;
function request(network: Network, codec: Codec, data: Exclude<ActorRequest, Claim | Inspect>): Promise<ActorRecord>;
async function request(network: Network, codec: Codec, data: ActorRequest, signal?: AbortSignal): Promise<ActorRecord | Inspected | undefined> {
  let record: ActorRecord | Inspected | { status: "idle" };
  const send = async (body: ActorRequest) => (await network.send<ActorRequest, typeof record>({
    kind: "object.invoke", head: { corrId: "", version: "" }, data: body,
  }, { signal })).data;
  try {
    record = await send(data);
  } catch (error) {
    if (objectConflict(error, "turn_lost")) throw new ObjectTurnLostError();
    if (objectConflict(error, "invocation_conflict")) {
      if (data.action !== "submit" || !isProtectedCodec(codec)) throw new ActorConflictError();
      const { name, key, invocationId } = data;
      const old = await request(network, codec, { action: "get", name, key, invocationId });
      if (old.method !== data.method || old.maxAttempts !== (data.maxAttempts ?? 3) ||
        !await sameInput(codec, invocationId, old.input, data.input)) throw new ActorConflictError();
      return old;
    }
    if (!isProtectedCodec(codec) || !(objectConflict(error, "message_conflict") ||
      objectConflict(error, "recipient_conflict"))) throw error;
    if (data.action !== "send" && data.action !== "checkpoint" && data.action !== "complete") throw error;
    const batch = data.action === "send" ? [data] : data.messages;
    if (!batch?.length) throw error;
    const recovered = await Promise.all(batch.map(item => recoverMessage(network, codec, item)));
    if (recovered.every((item, i) => item === batch[i])) throw error;
    try {
      record = await send(data.action === "send"
        ? { ...data, payload: recovered[0]!.payload }
        : { ...data, messages: recovered });
    } catch (retryError) {
      if (objectConflict(retryError, "turn_lost")) throw new ObjectTurnLostError();
      throw retryError;
    }
  }
  if (!isActorReply(record)) throw new Error("Invalid actor response");
  if (data.action === "inspect" || record.status === "inspected") {
    if (data.action !== "inspect" || record.status !== "inspected" ||
      record.name !== data.name || record.key !== data.key || record.entries.length > (data.limit ?? 50) ||
      (record.entries.length && record.entries[0]!.sequence <= (data.afterSequence ?? 0))
    ) throw new Error("Unexpected actor inspection");
    return record;
  }
  if (record.status === "idle" && data.action === "claim") return undefined;
  if (record.status === "idle" || record.name !== data.name ||
    ("method" in data && record.method !== data.method) ||
    (data.action === "claim" ? !record.turnToken :
      record.turnToken !== undefined || record.key !== data.key || record.invocationId !== data.invocationId) ||
    (data.action === "submit" && (record.maxAttempts !== (data.maxAttempts ?? 3) || !await sameInput(codec, data.invocationId, record.input, data.input))) ||
    (data.action === "cancel" && (record.status === "queued" || record.status === "running")) ||
    (data.action === "checkpoint" && (record.status !== "running" || record.checkpointIndex !== data.checkpointIndex + 1)) ||
    (data.action === "renew" && record.status !== "running") ||
    (data.action === "complete" && (record.checkpointIndex !== data.checkpointIndex ||
      (record.status !== "succeeded" && !(record.status === "queued" && data.ackSteeringThrough !== undefined)))) ||
    (data.action === "readsteering" && record.instructions === undefined) ||
    (data.action === "waitchild" && record.status !== "queued" && (record.status !== "suspended" ||
      record.child?.name !== data.targetName || record.child.key !== data.targetKey ||
      record.child.invocationId !== data.childInvocationId)) ||
    (data.action === "fail" && record.status !== "failed" && record.status !== "queued")
  ) throw new Error("Unexpected actor response");
  return record;
}

async function steering(codec: Codec, invocationId: string, value: unknown, options?: { instructionId: string }) {
  if (options === undefined) {
    return { action: "steer", instruction: await stablePayload(codec, value, { promiseId: invocationId, field: "value" }) } as const;
  }
  validateIdentifier(options.instructionId, "instructionId");
  return {
    action: "enqueueinstruction", instructionId: options.instructionId,
    instruction: await stablePayload(codec, value, { promiseId: invocationId, field: "value" }),
  } as const;
}

export class ActorClient {
  constructor(
    private readonly network: Network,
    readonly name: string,
    readonly key: string,
    private readonly codec: Codec = defaultCodec,
    private readonly workflowTarget?: string,
    private readonly workflowRoot?: string,
  ) {
    validateIdentifier(name, "name");
    validateIdentifier(key, "key");
  }

  /** Start a workflow with a stable ID. Repeating the call recovers the same root. */
  async startWorkflow(options: ActorWorkflowStartOptions): Promise<ActorWorkflowHandle> {
    validateIdentifier(options.workflowId, "workflowId");
    validateIdentifier(options.functionName, "functionName");
    if (options.version !== undefined) validateIdentifier(options.version, "version");
    if (!this.workflowTarget) throw new TypeError("workflowTarget is required for actor-to-workflow calls");
    if (this.workflowRoot !== undefined && options.workflowId !== this.workflowRoot) {
      throw new TypeError("Workflow start ID must match the scoped root ID");
    }
    const fn = options.version === undefined ? options.functionName : `${options.functionName}@${options.version}`;
    const param = await stablePayload(this.codec, { func: fn, args: options.args ?? [], kwargs: {} }, {
      promiseId: options.workflowId, field: "param",
    });
    await this.network.send({
      kind: "promise.create", head: { corrId: "", version: "" },
      data: {
        id: options.workflowId,
        timeoutAt: (this.network.now?.() ?? Date.now()) + 24 * 60 * 60 * 1000,
        param,
        tags: { "workflow:fn": options.functionName, "workflow:target": this.workflowTarget },
      },
    });
    return { id: options.workflowId };
  }

  callWorkflow(options: ActorWorkflowStartOptions): Promise<ActorWorkflowHandle> {
    return this.startWorkflow(options);
  }

  private address(invocationId: string) {
    validateIdentifier(invocationId, "invocationId");
    return { name: this.name, key: this.key, invocationId };
  }

  async submit(method: string, input: unknown, options: ActorSubmitOptions): Promise<ActorInvocation> {
    validateIdentifier(method, "method");
    const { invocationId, maxAttempts = 3 } = options;
    if (!Number.isInteger(maxAttempts) || maxAttempts < 1 || maxAttempts > 100) {
      throw new RangeError("maxAttempts must be an integer from 1 to 100");
    }
    return invocation(this.codec, await request(this.network, this.codec, {
      ...this.address(invocationId), action: "submit", method, maxAttempts,
      input: await stablePayload(this.codec, input, { promiseId: invocationId, field: "param" }),
    }));
  }

  async get(invocationId: string): Promise<ActorInvocation> {
    return invocation(this.codec, await request(this.network, this.codec, { ...this.address(invocationId), action: "get" }));
  }

  /** Page through retained invocations in submission order, without payloads or lease tokens. */
  async inspect({ afterSequence = 0, limit = 50 }: { afterSequence?: number; limit?: number } = {}): Promise<ActorInspection> {
    if (!Number.isInteger(afterSequence) || afterSequence < 0 || afterSequence > 0xffffffff) {
      throw new RangeError("afterSequence must be an unsigned 32-bit integer");
    }
    if (!Number.isInteger(limit) || limit < 1 || limit > 100) {
      throw new RangeError("limit must be an integer from 1 to 100");
    }
    const { name, key, entries, nextSequence } = await request(this.network, this.codec, {
      name: this.name, key: this.key, action: "inspect", afterSequence, limit,
    });
    return { name, key, entries, ...(nextSequence !== undefined && { nextSequence }) };
  }

  async cancel(invocationId: string): Promise<ActorInvocation> {
    return invocation(this.codec, await request(this.network, this.codec, { ...this.address(invocationId), action: "cancel" }));
  }

  async suspend(invocationId: string, waitId: string): Promise<ActorInvocation> {
    validateIdentifier(waitId, "waitId");
    return invocation(this.codec, await request(this.network, this.codec, {
      ...this.address(invocationId), action: "suspend", waitId,
    }));
  }

  /** Resume only the named wait. A stale or repeated decision conflicts. */
  async resume(invocationId: string, options: { waitId: string; value?: unknown }): Promise<ActorInvocation> {
    validateIdentifier(options?.waitId, "waitId");
    const { waitId, value } = options;
    const encoded = value === undefined ? undefined : await stablePayload(this.codec, value, { promiseId: invocationId, field: "value" });
    return invocation(this.codec, await request(this.network, this.codec, {
      ...this.address(invocationId), action: "resume", waitId, ...(encoded && { value: encoded }),
    }));
  }

  /** Supply a stable instructionId to enqueue durable steering. Omit it for the legacy claim-time slot. */
  async steer(invocationId: string, instruction: unknown, options?: { instructionId: string }): Promise<ActorInvocation> {
    return invocation(this.codec, await request(this.network, this.codec, {
      ...this.address(invocationId), ...(await steering(this.codec, invocationId, instruction, options)),
    }));
  }

  async send(invocationId: string, options: {
    messageId: string; targetName: string; targetKey: string; payload: unknown;
  }): Promise<ActorInvocation> {
    return invocation(this.codec, await request(this.network, this.codec, {
      ...this.address(invocationId), action: "send", ...await encodeMessage(this.codec, options),
    }));
  }
}

type Handler<S, I> = (ctx: ActorContext<S>, input: I) => unknown;

export class ActorWorker<S> {
  private readonly handlers = new Map<string, Handler<S, unknown>>();
  private readonly initialState: S;
  private readonly leaseMs: number;
  private readonly pollMs: number;
  private readonly workflowTarget: string | undefined;
  private readonly workflowRoot: string | undefined;
  private next = 0;

  constructor(
    private readonly network: Network,
    readonly name: string,
    initialState: S,
    options: ActorWorkerOptions = {},
    private readonly codec: Codec = defaultCodec,
  ) {
    validateIdentifier(name, "name");
    this.leaseMs = options.leaseMs ?? 30_000;
    this.pollMs = options.pollMs ?? 100;
    this.workflowTarget = options.workflowTarget;
    this.workflowRoot = options.workflowRoot;
    if (!Number.isInteger(this.leaseMs) || this.leaseMs < 1000 || this.leaseMs > 300_000) {
      throw new RangeError("leaseMs must be an integer between 1000 and 300000");
    }
    if (!Number.isInteger(this.pollMs) || this.pollMs < 1 || this.pollMs > 0x7fffffff) {
      throw new RangeError("pollMs must be a positive timer interval");
    }
    this.initialState = initialState;
  }

  register<I = unknown>(method: string, handler: Handler<S, I>): this {
    validateIdentifier(method, "method");
    if (typeof handler !== "function" || this.handlers.has(method)) throw new TypeError("Invalid or duplicate actor handler");
    this.handlers.set(method, handler as Handler<S, unknown>);
    return this;
  }

  async run(signal: AbortSignal): Promise<void> {
    while (!signal.aborted) {
      try {
        if (!await this.runOnce(signal)) await delay(this.pollMs, undefined, { signal });
      } catch (error) {
        if (signal.aborted) return;
        if (!(error instanceof ObjectTurnLostError)) throw error;
      }
    }
  }

  /** Claim at most one compatible head. Another worker can serve unrelated keys. */
  async runOnce(signal?: AbortSignal): Promise<ActorInvocation | undefined> {
    const methods = [...this.handlers.keys()];
    if (!methods.length) throw new TypeError("Register an actor handler before polling");
    for (let i = 0; i < methods.length; i++) {
      signal?.throwIfAborted();
      const method = methods[this.next]!;
      this.next = (this.next + 1) % methods.length;
      const start = performance.now();
      const grant = await request(this.network, this.codec, { action: "claim", name: this.name, method, leaseMs: this.leaseMs }, signal);
      if (grant) return this.execute(grant, this.handlers.get(method)!, start, signal);
    }
    return undefined;
  }

  private async execute(grant: Grant, handler: Handler<S, unknown>, start: number, signal?: AbortSignal) {
    const { name, key, invocationId, turnToken, attempt } = grant;
    const owner = { name, key, invocationId, turnToken };
    const stateId = actorStateId(name, key);
    const { network, codec, leaseMs, workflowTarget, workflowRoot } = this;
    const lease = new TurnLease(leaseMs, start + leaseMs, async () => {
      await request(network, codec, { ...owner, action: "renew", leaseMs });
    }, signal);
    let checkpointIndex = grant.checkpointIndex;
    let readThrough: number | undefined;
    const acknowledgement = () => readThrough === undefined ? {} : { ackSteeringThrough: readThrough };
    let writing = false;
    let closed = false;
    let uncertain = false;
    try {
      lease.check();
      let progress = grant.progress && await decodeActorValue(codec, grant.progress, invocationId, "value");
      const steeringValue = grant.steering
        ? await decodeActorValue(codec, grant.steering, invocationId, "value")
        : undefined;
      const resumeValue = grant.resumeValue
        ? await decodeActorValue(codec, grant.resumeValue, invocationId, "value")
        : undefined;
      const ctx: ActorContext<S> = {
        key, invocationId, attempt, signal: lease.signal,
        state: grant.state
          ? await decodeActorValue(codec, grant.state, stateId, "value") as S
          : structuredClone(this.initialState),
        get progress() { return progress; },
        get steering() { return steeringValue; },
        get resumeValue() { return resumeValue; },
        get checkpointIndex() { return checkpointIndex; },
        async checkpoint(next, options) {
          lease.check();
          if (closed || writing || uncertain) throw new Error("Await each checkpoint inside the handler");
          writing = true;
          try {
            const state = await stablePayload(codec, ctx.state, { promiseId: stateId, field: "value" });
            const value = await stablePayload(codec, next, { promiseId: invocationId, field: "value" });
            const messages = options?.messages && await encodeMessages(codec, options.messages);
            lease.check();
            const result = await request(network, codec, {
              ...owner, action: "checkpoint", state, progress: value, checkpointIndex,
              ...acknowledgement(),
              ...(messages === undefined ? {} : { messages }),
            });
            checkpointIndex = result.checkpointIndex;
            if (readThrough !== undefined) readThrough = 0;
            progress = await decodeActorValue(codec, result.progress!, invocationId, "value");
          } catch (error) {
            uncertain = true;
            throw error;
          } finally {
            writing = false;
          }
        },
        async suspend(waitId) {
          validateIdentifier(waitId, "waitId");
          lease.check();
          await request(network, codec, { ...owner, action: "suspend", waitId });
          closed = true;
          throw new ActorSuspended(waitId);
        },
        async steer(instruction, options) {
          lease.check();
          await request(network, codec, { ...owner, ...(await steering(codec, invocationId, instruction, options)) });
        },
        async readSteering() {
          lease.check();
          if (closed || writing || uncertain) throw new Error("Await the previous actor operation before reading steering");
          writing = true;
          try {
            const { instructions } = await request(network, codec, { ...owner, action: "readsteering" });
            lease.check();
            const fresh = instructions!.filter(item => item.sequence > (readThrough ?? 0));
            const decoded = await Promise.all(fresh.map(async item => ({
              ...item, instruction: await decodeActorValue(codec, item.instruction, invocationId, "value"),
            })));
            readThrough = fresh.at(-1)?.sequence ?? readThrough ?? 0;
            return decoded;
          } finally {
            writing = false;
          }
        },
        async send(options) {
          lease.check();
          const message = await encodeMessage(codec, options);
          lease.check();
          await request(network, codec, { ...owner, action: "send", ...message });
        },
        async callActor(options) {
          validateIdentifier(options.targetName, "targetName");
          validateIdentifier(options.targetKey, "targetKey");
          validateIdentifier(options.method, "method");
          validateIdentifier(options.childInvocationId, "childInvocationId");
          lease.check();
          return new ActorClient(network, options.targetName, options.targetKey, codec)
            .submit(options.method, options.input, { invocationId: options.childInvocationId });
        },
        async waitForChild({ name, key, invocationId }) {
          lease.check();
          if (closed || writing || uncertain) throw new Error("Await the previous actor operation before waiting for a child");
          writing = true;
          try {
            const child = await new ActorClient(network, name, key, codec).get(invocationId);
            lease.check();
            if (child.status === "succeeded" || child.status === "failed" || child.status === "cancelled") return child;
            await request(network, codec, {
              ...owner, action: "waitchild", targetName: name, targetKey: key, childInvocationId: invocationId,
            });
            closed = true;
            throw new WaitingForChild();
          } finally {
            writing = false;
          }
        },
        async callWorkflow(options) {
          return new ActorClient(network, name, key, codec, workflowTarget, workflowRoot).startWorkflow(options);
        },
      };
      let result: Value;
      let state: Value;
      try {
        const output = await handler(ctx, await decodeActorValue(codec, grant.input, invocationId, "param"));
        result = await stablePayload(codec, output, { promiseId: invocationId, field: "value" });
        state = await stablePayload(codec, ctx.state, { promiseId: stateId, field: "value" });
      } catch (error) {
        closed = true;
        if (error instanceof ActorSuspended || error instanceof WaitingForChild) {
          const record = await request(network, codec, { name, key, invocationId, action: "get" });
          return invocation(codec, record!);
        }
        lease.check();
        if (writing || uncertain) throw error;
        return invocation(codec, await request(network, codec, {
          ...owner, action: "fail", retryable: !(error instanceof ActorTerminalError),
        }));
      } finally {
        closed = true;
      }
      lease.check();
      if (writing || uncertain) throw new Error("Actor checkpoint was not confirmed");
      // A lost completion reply must never be translated into a second mutation.
      return invocation(codec, await request(network, codec, {
        ...owner, action: "complete", checkpointIndex, ...acknowledgement(),
        state, result,
      }));
    } finally {
      lease.stop();
    }
  }
}
