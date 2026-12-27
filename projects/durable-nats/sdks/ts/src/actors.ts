import { setTimeout as delay } from "node:timers/promises";
import { defaultCodec, isProtectedCodec, JsonBase64Codec, type Codec } from "./codec.js";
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

function checkActor(name: string, codec: Codec): void {
  validateIdentifier(name, "name");
  if (isProtectedCodec(codec)) throw new TypeError("Durable actors do not support protected codecs");
}

// Sort UTF-8 keys explicitly, including numeric-looking names that JSON.stringify reorders.
function sortedJson(value: unknown): string {
  if (Array.isArray(value)) return "[" + value.map(sortedJson).join(",") + "]";
  if (!isRecord(value)) return JSON.stringify(value);
  const keys = Object.keys(value).sort((a, b) => Buffer.compare(Buffer.from(a), Buffer.from(b)));
  return "{" + keys.map(k => JSON.stringify(k) + ":" + sortedJson(value[k])).join(",") + "}";
}

function stablePayload(codec: Codec, value: unknown): Value {
  const payload = encodeObject(codec, value);
  if (Object.getPrototypeOf(codec) === JsonBase64Codec.prototype) {
    payload.data = Buffer.from(sortedJson(value)).toString("base64url");
  }
  return payload;
}

function invocation(codec: Codec, record: ActorRecord): ActorInvocation {
  const { name, key, invocationId, method, sequence, attempt, maxAttempts, checkpointIndex, status } = record;
  return {
    name, key, invocationId, method, sequence, attempt, maxAttempts, checkpointIndex, status,
    input: decodeObject(codec, record.input),
    ...(record.progress && { progress: decodeObject(codec, record.progress) }),
    ...(record.result && { result: decodeObject(codec, record.result) }),
    ...(record.steering && { steering: decodeObject(codec, record.steering) }),
    ...(record.resumeValue && { resumeValue: decodeObject(codec, record.resumeValue) }),
    ...(record.waitId && { waitId: record.waitId }),
    ...(record.child && { child: record.child }),
  };
}

type Claim = Extract<ActorRequest, { action: "claim" }>;
type Inspect = Extract<ActorRequest, { action: "inspect" }>;
type Inspected = ActorInspection & { status: "inspected" };
type Grant = ActorRecord & { turnToken: string };

function request(network: Network, data: Claim, signal?: AbortSignal): Promise<Grant | undefined>;
function request(network: Network, data: Inspect): Promise<Inspected>;
function request(network: Network, data: Exclude<ActorRequest, Claim | Inspect>): Promise<ActorRecord>;
async function request(network: Network, data: ActorRequest, signal?: AbortSignal): Promise<ActorRecord | Inspected | undefined> {
  let record: ActorRecord | Inspected | { status: "idle" };
  try {
    const reply = await network.send<ActorRequest, typeof record>({
      kind: "object.invoke", head: { corrId: "", version: "" }, data,
    }, { signal });
    record = reply.data;
  } catch (error) {
    if (objectConflict(error, "invocation_conflict")) throw new ActorConflictError();
    if (objectConflict(error, "turn_lost")) throw new ObjectTurnLostError();
    throw error;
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
    (data.action === "submit" && (record.maxAttempts !== (data.maxAttempts ?? 3) || record.input.data !== data.input.data)) ||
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

function steering(codec: Codec, value: unknown, options?: { instructionId: string }) {
  if (options === undefined) return { action: "steer", instruction: encodeObject(codec, value) } as const;
  validateIdentifier(options.instructionId, "instructionId");
  return { action: "enqueueinstruction", instructionId: options.instructionId, instruction: stablePayload(codec, value) } as const;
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
    checkActor(name, codec);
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
    const param = encodeObject(this.codec, { func: fn, args: options.args ?? [], kwargs: {} });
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
    return invocation(this.codec, await request(this.network, {
      ...this.address(invocationId), action: "submit", method, maxAttempts, input: stablePayload(this.codec, input),
    }));
  }

  async get(invocationId: string): Promise<ActorInvocation> {
    return invocation(this.codec, await request(this.network, { ...this.address(invocationId), action: "get" }));
  }

  /** Page through retained invocations in submission order, without payloads or lease tokens. */
  async inspect({ afterSequence = 0, limit = 50 }: { afterSequence?: number; limit?: number } = {}): Promise<ActorInspection> {
    if (!Number.isInteger(afterSequence) || afterSequence < 0 || afterSequence > 0xffffffff) {
      throw new RangeError("afterSequence must be an unsigned 32-bit integer");
    }
    if (!Number.isInteger(limit) || limit < 1 || limit > 100) {
      throw new RangeError("limit must be an integer from 1 to 100");
    }
    const { name, key, entries, nextSequence } = await request(this.network, {
      name: this.name, key: this.key, action: "inspect", afterSequence, limit,
    });
    return { name, key, entries, ...(nextSequence !== undefined && { nextSequence }) };
  }

  async cancel(invocationId: string): Promise<ActorInvocation> {
    return invocation(this.codec, await request(this.network, { ...this.address(invocationId), action: "cancel" }));
  }

  async suspend(invocationId: string, waitId: string): Promise<ActorInvocation> {
    validateIdentifier(waitId, "waitId");
    return invocation(this.codec, await request(this.network, {
      ...this.address(invocationId), action: "suspend", waitId,
    }));
  }

  /** Resume only the named wait. A stale or repeated decision conflicts. */
  async resume(invocationId: string, options: { waitId: string; value?: unknown }): Promise<ActorInvocation> {
    validateIdentifier(options?.waitId, "waitId");
    const { waitId, value } = options;
    const encoded = value === undefined ? undefined : encodeObject(this.codec, value);
    return invocation(this.codec, await request(this.network, {
      ...this.address(invocationId), action: "resume", waitId, ...(encoded && { value: encoded }),
    }));
  }

  /** Supply a stable instructionId to enqueue durable steering. Omit it for the legacy claim-time slot. */
  async steer(invocationId: string, instruction: unknown, options?: { instructionId: string }): Promise<ActorInvocation> {
    return invocation(this.codec, await request(this.network, {
      ...this.address(invocationId), ...steering(this.codec, instruction, options),
    }));
  }

  async send(invocationId: string, options: {
    messageId: string; targetName: string; targetKey: string; payload: unknown;
  }): Promise<ActorInvocation> {
    for (const [value, field] of [[options.messageId, "messageId"], [options.targetName, "targetName"], [options.targetKey, "targetKey"]] as const) {
      validateIdentifier(value, field);
    }
    return invocation(this.codec, await request(this.network, {
      ...this.address(invocationId), action: "send", messageId: options.messageId,
      targetName: options.targetName, targetKey: options.targetKey, payload: encodeObject(this.codec, options.payload),
    }));
  }
}

type Handler<S, I> = (ctx: ActorContext<S>, input: I) => unknown;

export class ActorWorker<S> {
  private readonly handlers = new Map<string, Handler<S, unknown>>();
  private readonly initial: Value;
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
    checkActor(name, codec);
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
    this.initial = encodeObject(codec, initialState);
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
      const grant = await request(this.network, { action: "claim", name: this.name, method, leaseMs: this.leaseMs }, signal);
      if (grant) return this.execute(grant, this.handlers.get(method)!, start, signal);
    }
    return undefined;
  }

  private async execute(grant: Grant, handler: Handler<S, unknown>, start: number, signal?: AbortSignal) {
    const { name, key, invocationId, turnToken, attempt } = grant;
    const owner = { name, key, invocationId, turnToken };
    const { network, codec, leaseMs, workflowTarget, workflowRoot } = this;
    const lease = new TurnLease(leaseMs, start + leaseMs, async () => {
      await request(network, { ...owner, action: "renew", leaseMs });
    }, signal);
    let checkpointIndex = grant.checkpointIndex;
    let readThrough: number | undefined;
    const acknowledgement = () => readThrough === undefined ? {} : { ackSteeringThrough: readThrough };
    let writing = false;
    let closed = false;
    let uncertain = false;
    try {
      lease.check();
      let progress = grant.progress && decodeObject(codec, grant.progress);
      const ctx: ActorContext<S> = {
        key, invocationId, attempt, signal: lease.signal,
        state: decodeObject(codec, grant.state ?? structuredClone(this.initial)) as S,
        get progress() { return progress; },
        get steering() { return grant.steering ? decodeObject(codec, grant.steering) : undefined; },
        get resumeValue() { return grant.resumeValue ? decodeObject(codec, grant.resumeValue) : undefined; },
        get checkpointIndex() { return checkpointIndex; },
        async checkpoint(next, options) {
          lease.check();
          if (closed || writing || uncertain) throw new Error("Await each checkpoint inside the handler");
          const state = encodeObject(codec, ctx.state);
          const value = encodeObject(codec, next);
          const messages: ActorMessage[] | undefined = options?.messages?.map(message => {
            for (const [field, item] of [["messageId", message.messageId], ["targetName", message.targetName], ["targetKey", message.targetKey]] as const) {
              validateIdentifier(item, field);
            }
            return {
              messageId: message.messageId,
              targetName: message.targetName,
              targetKey: message.targetKey,
              payload: encodeObject(codec, message.payload),
            };
          });
          writing = true;
          try {
            const result = await request(network, {
              ...owner, action: "checkpoint", state, progress: value, checkpointIndex,
              ...acknowledgement(),
              ...(messages === undefined ? {} : { messages }),
            });
            checkpointIndex = result.checkpointIndex;
            if (readThrough !== undefined) readThrough = 0;
            progress = decodeObject(codec, result.progress!);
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
          await request(network, { ...owner, action: "suspend", waitId });
          closed = true;
          throw new ActorSuspended(waitId);
        },
        async steer(instruction, options) {
          lease.check();
          await request(network, { ...owner, ...steering(codec, instruction, options) });
        },
        async readSteering() {
          lease.check();
          if (closed || writing || uncertain) throw new Error("Await the previous actor operation before reading steering");
          writing = true;
          try {
            const { instructions } = await request(network, { ...owner, action: "readsteering" });
            lease.check();
            const fresh = instructions!.filter(item => item.sequence > (readThrough ?? 0))
              .map(item => ({ ...item, instruction: decodeObject(codec, item.instruction) }));
            readThrough = fresh.at(-1)?.sequence ?? readThrough ?? 0;
            return fresh;
          } finally {
            writing = false;
          }
        },
        async send(options) {
          for (const [value, field] of [[options.messageId, "messageId"], [options.targetName, "targetName"], [options.targetKey, "targetKey"]] as const) {
            validateIdentifier(value, field);
          }
          lease.check();
          await request(network, {
            ...owner, action: "send", messageId: options.messageId, targetName: options.targetName,
            targetKey: options.targetKey, payload: encodeObject(codec, options.payload),
          });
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
            await request(network, {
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
        const output = await handler(ctx, decodeObject(codec, grant.input));
        result = encodeObject(codec, output);
        state = encodeObject(codec, ctx.state);
      } catch (error) {
        closed = true;
        if (error instanceof ActorSuspended || error instanceof WaitingForChild) {
          const record = await request(network, { name, key, invocationId, action: "get" });
          return invocation(codec, record!);
        }
        lease.check();
        if (writing || uncertain) throw error;
        return invocation(codec, await request(network, {
          ...owner, action: "fail", retryable: !(error instanceof ActorTerminalError),
        }));
      } finally {
        closed = true;
      }
      lease.check();
      if (writing || uncertain) throw new Error("Actor checkpoint was not confirmed");
      // A lost completion reply must never be translated into a second mutation.
      return invocation(codec, await request(network, {
        ...owner, action: "complete", checkpointIndex, ...acknowledgement(),
        state, result,
      }));
    } finally {
      lease.stop();
    }
  }
}
