/**
 * Context passed to registered worker functions.
 *
 * ctx.step()    - local durable child (yield* ctx.step(fn, ...args))
 * ctx.rpc()     - remote durable child (yield* ctx.rpc(fn, ...args))
 * ctx.sleep()   - durable sleep timer (yield* ctx.sleep(ms))
 * ctx.detached()- fire-and-forget remote task (yield* ctx.detached(fn, ...args))
 *
 * Wire protocol note:
 *   Child promises do NOT include "workflow:origin" in their tags. The server
 *   validates tag-origin vs head-origin only when both are non-empty. Omitting
 *   the tag avoids the cross-field check (matching the Rust SDK's behavior).
 */

import { deliverySubject, type Network } from "./network.js";
import { deferredValue, type Codec } from "./codec.js";
import type { RetryAttemptScope } from "./retry.js";
import type { PromiseCreateData, Value } from "./wire.js";
import { validateFunctionVersion } from "./wire.js";
import type { SignalBindResponseData, SignalReceiveResponseData } from "./wire.js";
import {
  decodeSignalReceiveResult,
  validateSignalGeneration,
  type SignalBindResult,
  type SignalReceiveResult,
} from "./signals.js";
import type { FunctionRegistry } from "./registry.js";
import type {
  Effect,
  RunEffect,
  BeginRunEffect,
  RpcEffect,
  BeginRpcEffect,
  AwaitFutureEffect,
  SleepEffect,
  DetachedEffect,
  VersionEffect,
  RecordedEffect,
  RaceEffect,
  RaceBranchEffect,
  RaceResult,
  TimedWaitResult,
  SignalBindEffect,
  SignalReceiveEffect,
  CompensationEffect,
} from "./coroutine.js";
import { Future, RACE_CHOICE_NAME } from "./coroutine.js";
import { ARGS_TAG, digestArgs } from "./errors.js";
import { NOW_NAME, RANDOM_NAME, UUID_NAME } from "./registry.js";
import { externalWaitCreateData, type ExternalWaitOptions } from "./waits.js";
import {
  isWorkflowDefinition,
  type WorkflowDefinition,
} from "./definition.js";
import { CleanupHookAlreadyRegisteredError, RunCanceledError } from "./errors.js";
import type {
  CancellationNotice,
  CancellationRecord,
  CleanupHook,
  ContextCancellation,
} from "./cancellation.js";
import {
  CompensationPlan,
  type CompensationPlanLike,
  type CompensationRunResult,
  type CompensateOptions,
  type ResolvedCompensationAction,
} from "./compensation.js";

const NEVER_ABORTED_SIGNAL = new AbortController().signal;

// StepEffect and BeginStepEffect are aliases for RunEffect and BeginRunEffect.
// They are not separate types - the kind strings in the effects are unchanged.
type StepEffect = RunEffect;
type BeginStepEffect = BeginRunEffect;

export interface ContextInfo {
  corrId: string;
  /**
   * Application failures charged to this task. This is the retained run-wide
   * count when the engine supports retry accounting, and a worker-local count
   * otherwise. Telemetry only.
   */
  retryAttempt?: number;
  /** Whether `retryAttempt` is run-wide or worker-local for this execution. */
  retryAttemptScope?: RetryAttemptScope;
  /** @deprecated Use retryAttempt. Kept as an alias for compatibility. */
  attempt?: number;
  network: Network;
  codec: Codec;
  pid: string;
  ttl: number;
  group: string;
  registry: FunctionRegistry;
  /** Parent timeout (epoch ms). Defaults to far future. */
  parentTimeout?: number;
  /** @internal Deployment version applied by a derived context. */
  callVersion?: string | undefined;
  /** @internal Sequence state shared by contexts derived with `with()`. */
  sequenceState?: { value: number } | undefined;
  /** @internal Worker cancellation observation for this execution. */
  cancellation?: ContextCancellation | undefined;
  /** @internal Shared cleanup-hook registration for derived contexts. */
  cleanupRegistration?: { hook?: CleanupHook } | undefined;
  /** @internal Most recently claimed child in this execution. */
  lastChildId?: string | undefined;
}

export interface ContextCallOptions {
  /** Target worker group for remote children. The durable origin stays unchanged. */
  group?: string;
  /** Deployment function version for child calls made through this context. */
  version?: string;
}

/** Per-function type for generator functions accepted by the runtime. */
export type GeneratorFn<T = unknown> = (ctx: Context, ...args: unknown[]) => Generator<Effect, T, unknown>;
export type AnyFn = (ctx: Context, ...args: unknown[]) => unknown;

/** A context call that can be used as a race branch. */
export type RaceBranch<T> = Generator<RaceBranchEffect, T, unknown>;

/** Result type carried by a race branch. */
export type RaceBranchValue<B> = B extends RaceBranch<infer T> ? T : never;

export interface TimedWaitOptions {
  /** Absolute epoch-ms deadline. Mutually exclusive with timeoutMs. */
  timeoutAt?: number;
  /** Relative deadline from the worker clock. Mutually exclusive with timeoutAt. */
  timeoutMs?: number;
}

export interface SignalReceiveContextOptions {
  /** Generation performing the receive. Defaults to the active generation. */
  generation?: number;
  /**
   * Zero-based consume position for this generation and signal. Keep the
   * same cursor on replay so the same assignment is observed.
   */
  cursor?: number;
  /** Suspend the running task until a send arrives. */
  wait?: boolean;
}

export class Context {
  readonly corrId: string;
  /**
   * Application failures charged to this task. Run-wide when
   * `retryAttemptScope` is `"run-wide"`, otherwise worker-local.
   */
  readonly retryAttempt: number;
  /** Whether `retryAttempt` came from the engine or this worker process. */
  readonly retryAttemptScope: RetryAttemptScope;
  /** @deprecated Use retryAttempt. This is the same counter, not a delivery count. */
  readonly attempt: number;

  private readonly network: Network;
  private readonly codec: Codec;
  private readonly pid: string;
  private readonly ttl: number;
  private readonly group: string;
  private readonly registry: FunctionRegistry;
  private readonly parentTimeout: number;
  private readonly callVersion: string | undefined;
  private readonly sequenceState: { value: number };
  private readonly cancellation: ContextCancellation | undefined;
  private readonly cleanupRegistration: { hook?: CleanupHook };
  private lastChildIdValue: string | undefined;
  private readonly info: ContextInfo;

  constructor(info: ContextInfo) {
    this.cleanupRegistration = info.cleanupRegistration ?? {};
    this.info = { ...info, cleanupRegistration: this.cleanupRegistration };
    this.lastChildIdValue = info.lastChildId;
    this.corrId = info.corrId;
    this.cancellation = info.cancellation;
    const retryAttempt = info.retryAttempt ?? info.attempt ?? 0;
    this.retryAttempt = retryAttempt;
    this.retryAttemptScope = info.retryAttemptScope ?? "worker-local";
    this.attempt = retryAttempt;
    this.network = info.network;
    this.codec = info.codec;
    this.pid = info.pid;
    this.ttl = info.ttl;
    this.group = info.group;
    this.registry = info.registry;
    this.callVersion = info.callVersion;
    this.sequenceState = info.sequenceState ?? { value: 0 };
    this.parentTimeout =
      info.parentTimeout ?? (this.network.now?.() ?? Date.now()) + 24 * 60 * 60 * 1000;
  }

  /**
   * Override the deployment version or remote worker group for child calls.
   * Derived views share their parent's durable origin and child sequence.
   */
  with(options: ContextCallOptions): Context {
    this.assertNotCanceled();
    if (options.version !== undefined) validateFunctionVersion(options.version);
    if (options.group !== undefined && (typeof options.group !== "string" || !options.group.trim())) {
      throw new TypeError("ctx.with(): group must be a non-empty string");
    }
    return new Context({
      ...this.info,
      callVersion: options.version,
      group: options.group ?? this.group,
      sequenceState: this.sequenceState,
      cancellation: this.cancellation,
      cleanupRegistration: this.cleanupRegistration,
      lastChildId: this.lastChildIdValue,
    });
  }

  /** The child ID most recently claimed by this context, when one exists. */
  get lastChildId(): string | undefined {
    return this.lastChildIdValue;
  }

  /**
   * The ID the next ordinary child will use without consuming a sequence
   * position. Capture this before a step when a later compensation plan
   * needs to name that child.
   */
  nextChildId(): string {
    return `${this.corrId}.${this.sequenceState.value}`;
  }

  /** True once the worker has observed a winning cancellation for this run. */
  get cancelled(): boolean {
    return this.cancellation?.cancelled ?? false;
  }

  /** Aborted at the same observation point as `cancelled`. */
  get signal(): AbortSignal {
    return this.cancellation?.signal ?? NEVER_ABORTED_SIGNAL;
  }

  /** The cancellation notice or record observed by the worker, when present. */
  get cancellationRecord(): CancellationNotice | CancellationRecord | undefined {
    return this.cancellation?.record ?? this.cancellation?.notice;
  }

  /**
   * Register the single cleanup hook for this execution. Registering twice
   * throws; the hook starts when the worker observes the cancellation.
   */
  onCancellation(hook: CleanupHook): void {
    if (this.cancellation !== undefined) {
      this.cancellation.registerCleanup(hook);
      return;
    }
    if (this.cleanupRegistration.hook !== undefined) {
      throw new CleanupHookAlreadyRegisteredError(this.corrId);
    }
    this.cleanupRegistration.hook = hook;
  }

  /** Alias for onCancellation(). */
  registerCleanup(hook: CleanupHook): void {
    this.onCancellation(hook);
  }

  private assertNotCanceled(): void {
    const cancellation = this.cancellation;
    if (cancellation?.cancelled !== true) return;
    throw new RunCanceledError(cancellation.runId, {
      parentId: cancellation.parentId,
      notice: cancellation.record ?? cancellation.notice,
    });
  }

  /**
   * Execute a local durable child function as a durable step.
   *
   * Use with yield*:
   *   const result = yield* ctx.step(myFn, arg1, arg2);
   */
  step<Input, Output>(
    definition: WorkflowDefinition<Input, Output>,
    input: Input,
  ): Generator<StepEffect, Output, unknown>;
  step<T>(fn: AnyFn | GeneratorFn<T>, ...args: unknown[]): Generator<StepEffect, T, unknown>;
  *step(
    fnOrDefinition: unknown,
    ...args: unknown[]
  ): Generator<StepEffect, unknown, unknown> {
    this.assertNotCanceled();
    if (isWorkflowDefinition(fnOrDefinition)) {
      const version = this.callVersion ?? fnOrDefinition.version;
      const fn = this.registry.get(fnOrDefinition.name, version)?.fn ??
        fnOrDefinition.handler;
      if (typeof fn !== "function") {
        throw new Error(`ctx.step(): no handler registered for "${fnOrDefinition.name}"`);
      }
      return yield* this.stepEffect(fn as AnyFn, fnOrDefinition.name, [args[0]], version);
    }
    if (typeof fnOrDefinition !== "function") {
      throw new TypeError("ctx.step() requires a function or workflow definition");
    }
    return yield* this.stepEffect(
      fnOrDefinition as AnyFn | GeneratorFn<unknown>,
      undefined,
      args,
      this.callVersion,
    );
  }

  private *stepEffect<T>(
    fn: AnyFn | GeneratorFn<T>,
    explicitName: string | undefined,
    args: unknown[],
    version: string | undefined,
  ): Generator<StepEffect, T, unknown> {
    const { id, seq } = this.claimChild();
    this.lastChildIdValue = id;
    const fnName = explicitName ?? (fn.name || id);
    const timeoutAt = this.parentTimeout;
    const param = this.encodeArgs(args, id);

    const createReq: PromiseCreateData = {
      id,
      timeoutAt,
      param,
      tags: {
        ...this.argsTag(args),
        "workflow:scope": "local",
        "workflow:branch": this.corrId,
        "workflow:parent": this.corrId,
        "workflow:fn": fnName,
        "workflow:invoke": fnName,
        ...this.versionTags(version),
      },
    };

    const effect: StepEffect = {
      kind: "run",
      id,
      seq,
      fn: fn as (...args: unknown[]) => unknown,
      fnName,
      args,
      createReq,
    };

    const received = yield effect;
    return received as T;
  }

  /**
   * @deprecated Use ctx.step() instead.
   */
  *run<T>(fn: AnyFn | GeneratorFn<T>, ...args: unknown[]): Generator<RunEffect, T, unknown> {
    return yield* this.step<T>(fn, ...args);
  }

  /**
   * Fan-out: start a local durable child step without blocking.
   *
   * Returns a Future<T> immediately; the child runs concurrently. Multiple
   * beginStep calls can be in-flight at the same time. All in-flight children
   * are flushed (via Promise.all) when the generator returns or encounters a
   * remote suspension.
   *
   * Use with yield*:
   *   const fa = yield* ctx.beginStep(childA, argA);
   *   const fb = yield* ctx.beginStep(childB, argB);
   *   // fa and fb execute concurrently; their results settle the futures.
   */
  beginStep<Input, Output>(
    definition: WorkflowDefinition<Input, Output>,
    input: Input,
  ): Generator<BeginStepEffect, Future<Output>, unknown>;
  beginStep<T>(fn: AnyFn | GeneratorFn<T>, ...args: unknown[]): Generator<BeginStepEffect, Future<T>, unknown>;
  *beginStep(
    fnOrDefinition: unknown,
    ...args: unknown[]
  ): Generator<BeginStepEffect, Future<unknown>, unknown> {
    this.assertNotCanceled();
    if (isWorkflowDefinition(fnOrDefinition)) {
      const version = this.callVersion ?? fnOrDefinition.version;
      const fn = this.registry.get(fnOrDefinition.name, version)?.fn ??
        fnOrDefinition.handler;
      if (typeof fn !== "function") {
        throw new Error(`ctx.beginStep(): no handler registered for "${fnOrDefinition.name}"`);
      }
      return yield* this.beginStepEffect(
        fn as AnyFn,
        fnOrDefinition.name,
        [args[0]],
        version,
      );
    }
    if (typeof fnOrDefinition !== "function") {
      throw new TypeError("ctx.beginStep() requires a function or workflow definition");
    }
    return yield* this.beginStepEffect(
      fnOrDefinition as AnyFn | GeneratorFn<unknown>,
      undefined,
      args,
      this.callVersion,
    );
  }

  private *beginStepEffect<T>(
    fn: AnyFn | GeneratorFn<T>,
    explicitName: string | undefined,
    args: unknown[],
    version: string | undefined,
  ): Generator<BeginStepEffect, Future<T>, unknown> {
    const { id, seq } = this.claimChild();
    this.lastChildIdValue = id;
    const fnName = explicitName ?? (fn.name || id);
    const timeoutAt = this.parentTimeout;
    const param = this.encodeArgs(args, id);

    const createReq: PromiseCreateData = {
      id,
      timeoutAt,
      param,
      tags: {
        ...this.argsTag(args),
        "workflow:scope": "local",
        "workflow:branch": this.corrId,
        "workflow:parent": this.corrId,
        "workflow:fn": fnName,
        "workflow:invoke": fnName,
        ...this.versionTags(version),
      },
    };

    const effect: BeginStepEffect = {
      kind: "begin-run",
      id,
      seq,
      fn: fn as (...args: unknown[]) => unknown,
      fnName,
      args,
      createReq,
    };

    const received = yield effect;
    return received as Future<T>;
  }

  /**
   * @deprecated Use ctx.beginStep() instead.
   */
  *beginRun<T>(fn: AnyFn | GeneratorFn<T>, ...args: unknown[]): Generator<BeginRunEffect, Future<T>, unknown> {
    return yield* this.beginStep<T>(fn, ...args);
  }

  /**
   * Remote durable call - dispatches to a worker group, coroutine suspends.
   *
   * Use with yield*:
   *   const result = yield* ctx.rpc(myFn, arg1);
   */
  rpc<Input, Output>(
    definition: WorkflowDefinition<Input, Output>,
    input: Input,
  ): Generator<RpcEffect, Output, unknown>;
  rpc<T>(fn: AnyFn | string, ...args: unknown[]): Generator<RpcEffect, T, unknown>;
  *rpc(
    fnOrDefinition: unknown,
    ...args: unknown[]
  ): Generator<RpcEffect, unknown, unknown> {
    return yield this.rpcEffect(fnOrDefinition, args);
  }

  /** Start a remote child at a single journal position and continue dispatching. */
  beginRpc<Input, Output>(
    definition: WorkflowDefinition<Input, Output>,
    input: Input,
  ): Generator<BeginRpcEffect, Future<Output>, unknown>;
  beginRpc<T>(fn: AnyFn | string, ...args: unknown[]): Generator<BeginRpcEffect, Future<T>, unknown>;
  *beginRpc(
    fnOrDefinition: unknown,
    ...args: unknown[]
  ): Generator<BeginRpcEffect, Future<unknown>, unknown> {
    const call = this.rpcEffect(fnOrDefinition, args);
    return (yield { kind: "begin-rpc", seq: call.seq, call }) as Future<unknown>;
  }

  /** Read a future created in this attempt, suspending for a pending durable child. */
  *awaitFuture<T>(future: Future<T>): Generator<AwaitFutureEffect, T, unknown> {
    this.assertNotCanceled();
    return (yield { kind: "await-future", future }) as T;
  }

  private rpcEffect(fnOrDefinition: unknown, args: unknown[]): RpcEffect {
    this.assertNotCanceled();
    let fnName: string | undefined;
    let version = this.callVersion;
    if (isWorkflowDefinition(fnOrDefinition)) {
      fnName = fnOrDefinition.name;
      args = [args[0]];
      version ??= fnOrDefinition.version;
    } else if (typeof fnOrDefinition === "string" || typeof fnOrDefinition === "function") {
      fnName = typeof fnOrDefinition === "string" ? fnOrDefinition : fnOrDefinition.name || undefined;
    } else {
      throw new TypeError("ctx.rpc() requires a function, name, or workflow definition");
    }
    const { id, seq } = this.claimChild();
    this.lastChildIdValue = id;
    const resolvedName = fnName === undefined ? id : fnName;
    const target = `nats://${deliverySubject(this.group, this.network)}`;
    const timeoutAt = this.parentTimeout;
    const param = this.encodeArgs(args, id);

    const createReq: PromiseCreateData = {
      id,
      timeoutAt,
      param,
      tags: {
        ...this.argsTag(args),
        "workflow:scope": "global",
        "workflow:target": target,
        "workflow:branch": id,
        "workflow:parent": this.corrId,
        "workflow:fn": resolvedName,
        "workflow:invoke": resolvedName,
        ...this.versionTags(version),
      },
    };

    return {
      kind: "rpc",
      id,
      seq,
      fnName: resolvedName,
      args,
      createReq,
    };
  }

  /**
   * Durable sleep - suspends until the timer fires.
   *
   * Use with yield*:
   *   yield* ctx.sleep(2000); // sleep 2 seconds
   */
  *sleep(ms: number): Generator<SleepEffect, void, unknown> {
    this.assertNotCanceled();
    const { id, seq } = this.claimChild();
    this.lastChildIdValue = id;
    const until = (this.network.now?.() ?? Date.now()) + ms;
    const timeoutAt = Math.min(until, this.parentTimeout);

    const createReq: PromiseCreateData = {
      id,
      timeoutAt,
      param: { headers: {}, data: "" },
      tags: {
        "workflow:scope": "global",
        "workflow:branch": id,
        "workflow:parent": this.corrId,
        "workflow:timer": "true",
      },
    };

    const effect: SleepEffect = {
      kind: "sleep",
      id,
      seq,
      until,
      createReq,
    };

    yield effect;
  }

  /**
   * Await a one-time external value by ID, creating its promise if needed.
   *
   * The ID identifies the wait independently of the workflow sequence number.
   * The first settlement supplies the outcome on replay. A rejected wait or
   * an ID already used for an ordinary promise throws into the generator.
   *
   * Use with yield*:
   *   const approval = yield* ctx.external<Approval>("order-42/approval");
   */
  *external<T>(id: string, opts: ExternalWaitOptions = {}): Generator<SleepEffect, T, unknown> {
    this.assertNotCanceled();
    const createReq = externalWaitCreateData(id, opts.timeoutAt);
    this.lastChildIdValue = id;
    const effect: SleepEffect = {
      kind: "sleep",
      id,
      until: createReq.timeoutAt,
      createReq,
    };
    return (yield effect) as T;
  }

  /**
   * Activates or confirms the generation that owns a durable signal inbox.
   *
   * Use with yield*:
   *   yield* ctx.signalBind("order-42", 2);
   */
  *signalBind(
    inbox: string,
    generation: number,
  ): Generator<SignalBindEffect, SignalBindResult, unknown> {
    this.assertNotCanceled();
    validateSignalGeneration(generation);
    const response = (yield {
      kind: "signal-bind",
      inbox,
      generation,
    }) as SignalBindResponseData;
    return {
      inbox: response.inbox,
      activeGeneration: response.activeGeneration,
      taskId: response.taskId,
    };
  }

  /**
   * Receives from a durable signal inbox. The same `(generation, signal,
   * cursor)` assignment is replay-stable, so keep the cursor explicit when
   * the workflow must observe the same message again after replay.
   *
   * Use with yield*:
   *   const delivery = yield* ctx.signalReceive<Approval>("order-42", "approval", { cursor: 0 });
   */
  *signalReceive<T = unknown>(
    inbox: string,
    signal: string,
    opts: SignalReceiveContextOptions = {},
  ): Generator<SignalReceiveEffect, SignalReceiveResult<T>, unknown> {
    this.assertNotCanceled();
    if (opts.generation !== undefined) {
      validateSignalGeneration(opts.generation);
    }
    const response = (yield {
      kind: "signal-receive",
      inbox,
      signal,
      ...(opts.generation !== undefined ? { generation: opts.generation } : {}),
      ...(opts.cursor !== undefined ? { cursor: opts.cursor } : {}),
      wait: opts.wait === true,
    }) as SignalReceiveResponseData;
    if (this.codec.protected === true) {
      return response as unknown as SignalReceiveResult<T>;
    }
    return decodeSignalReceiveResult<T>(this.codec, response);
  }

  /**
   * Wait for the first branch to settle in the engine, then return its value.
   *
   * Branches are created at fixed journal positions before the race waits.
   * The winner is the settled branch with the lowest engine settlement
   * sequence, including a rejected branch. A rejected winner throws into the
   * generator.
   *
   * Use with yield*:
   *   const result = yield* ctx.race([
   *     ctx.rpc<Decision>(decide, orderId),
   *     ctx.sleep(60_000),
   *   ]);
   */
  *race<const B extends readonly RaceBranch<unknown>[]>(
    branches: B,
  ): Generator<RaceEffect, RaceResult<RaceBranchValue<B[number]>>, unknown> {
    this.assertNotCanceled();
    return yield* this.raceInternal<RaceBranchValue<B[number]>>(
      branches as unknown as readonly RaceBranch<RaceBranchValue<B[number]> | void>[],
      true,
    );
  }

  /**
   * Wait for a branch or a deadline, whichever the engine settles first.
   *
   * The deadline is a workflow-owned timer child. The timer wins at exactly
   * the deadline. A rejected awaited branch throws; a timeout returns
   * `{ kind: "timedOut" }`.
   *
   * Use with yield*:
   *   const approval = yield* ctx.waitFor<Decision>("order-42/approval", {
   *     timeoutMs: 60_000,
   *   });
   */
  waitFor<T>(
    id: string,
    opts: TimedWaitOptions,
  ): Generator<RaceEffect, TimedWaitResult<T>, unknown>;
  waitFor<T>(
    branch: RaceBranch<T>,
    opts: TimedWaitOptions,
  ): Generator<RaceEffect, TimedWaitResult<T>, unknown>;
  *waitFor<T>(
    branchOrId: RaceBranch<T> | string,
    opts: TimedWaitOptions,
  ): Generator<RaceEffect, TimedWaitResult<T>, unknown> {
    this.assertNotCanceled();
    if (opts.timeoutAt === undefined && opts.timeoutMs === undefined) {
      throw new TypeError("ctx.waitFor() requires timeoutAt or timeoutMs");
    }
    if (opts.timeoutAt !== undefined && opts.timeoutMs !== undefined) {
      throw new TypeError("ctx.waitFor() accepts only one of timeoutAt and timeoutMs");
    }
    let requested: number;
    if (opts.timeoutAt !== undefined) {
      if (!Number.isSafeInteger(opts.timeoutAt) || opts.timeoutAt < 0) {
        throw new RangeError(`ctx.waitFor(): timeoutAt must be a non-negative safe integer, got ${opts.timeoutAt}`);
      }
      requested = opts.timeoutAt;
    } else {
      if (!Number.isFinite(opts.timeoutMs) || (opts.timeoutMs as number) < 0) {
        throw new RangeError(`ctx.waitFor(): timeoutMs must be a non-negative finite number, got ${opts.timeoutMs}`);
      }
      requested = (this.network.now?.() ?? Date.now()) + Math.floor(opts.timeoutMs as number);
    }
    const timeoutAt = Math.min(requested, this.parentTimeout);
    const branch = typeof branchOrId === "string"
      ? this.external<T>(branchOrId)
      : branchOrId;
    const result = yield* this.raceInternal<T | void>([branch, this.timerAt(timeoutAt)], false);
    if (result.index === 1) {
      return { kind: "timedOut" };
    }
    return { kind: "resolved", value: result.value as T };
  }

  private *raceInternal<T>(
    branches: readonly RaceBranch<T | void>[],
    requireFiniteTimeouts: boolean,
  ): Generator<RaceEffect, RaceResult<T>, unknown> {
    if (branches.length === 0) {
      throw new TypeError("ctx.race() requires at least one branch");
    }
    const choice = this.claimChild();
    const branchEffects: RaceBranchEffect[] = [];
    for (const branch of branches) {
      if (branch === null || typeof branch !== "object" || typeof branch.next !== "function") {
        throw new TypeError("ctx.race() branches must be context calls such as ctx.rpc() or ctx.sleep()");
      }
      const iteration = branch.next();
      if (iteration.done) {
        throw new TypeError("ctx.race() branch did not yield an effect");
      }
      const effect = (iteration as IteratorYieldResult<RaceBranchEffect>).value;
      const kind = (effect as { kind?: unknown }).kind;
      if (kind !== "run" && kind !== "rpc" && kind !== "sleep") {
        throw new TypeError(`ctx.race() does not support ${String(kind)} branches`);
      }
      branchEffects.push(effect);
    }

    let lastSeq = choice.seq;
    for (const effect of branchEffects) {
      if (effect.seq !== undefined) lastSeq = Math.max(lastSeq, effect.seq);
    }
    const choiceCreateReq: PromiseCreateData = {
      id: choice.id,
      timeoutAt: this.parentTimeout,
      param: { headers: {}, data: "" },
      tags: {
        "workflow:scope": "local",
        "workflow:branch": this.corrId,
        "workflow:parent": this.corrId,
        "workflow:fn": RACE_CHOICE_NAME,
      },
    };
    const effect: RaceEffect = {
      kind: "race",
      id: choice.id,
      seq: lastSeq,
      choice: {
        kind: "race-choice",
        id: choice.id,
        seq: choice.seq,
        fnName: RACE_CHOICE_NAME,
        createReq: choiceCreateReq,
      },
      branches: branchEffects,
      requireFiniteTimeouts,
    };
    return (yield effect) as RaceResult<T>;
  }

  private *timerAt(timeoutAt: number): Generator<SleepEffect, void, unknown> {
    const { id, seq } = this.claimChild();
    const createReq: PromiseCreateData = {
      id,
      timeoutAt,
      param: { headers: {}, data: "" },
      tags: {
        "workflow:scope": "global",
        "workflow:branch": id,
        "workflow:parent": this.corrId,
        "workflow:timer": "true",
      },
    };
    yield { kind: "sleep", id, seq, until: timeoutAt, createReq };
  }

  /**
   * Detached fire-and-forget task - starts a root-level durable task whose
   * lifecycle is independent of this coroutine.
   *
   * Use with yield*:
   *   yield* ctx.detached(myFn, arg1);
   */
  detached<Input, Output>(
    definition: WorkflowDefinition<Input, Output>,
    input: Input,
  ): Generator<DetachedEffect, void, unknown>;
  detached(fn: AnyFn | string, ...args: unknown[]): Generator<DetachedEffect, void, unknown>;
  *detached(
    fnOrDefinition: unknown,
    ...args: unknown[]
  ): Generator<DetachedEffect, void, unknown> {
    this.assertNotCanceled();
    if (isWorkflowDefinition(fnOrDefinition)) {
      yield* this.detachedEffect(
        fnOrDefinition.name,
        [args[0]],
        this.callVersion ?? fnOrDefinition.version,
      );
      return;
    }
    if (typeof fnOrDefinition !== "string" && typeof fnOrDefinition !== "function") {
      throw new TypeError("ctx.detached() requires a function, name, or workflow definition");
    }
    const fn = fnOrDefinition;
    yield* this.detachedEffect(
      typeof fn === "string" ? fn : fn.name || undefined,
      args,
      this.callVersion,
    );
  }

  private *detachedEffect(
    fnName: string | undefined,
    args: unknown[],
    version: string | undefined,
  ): Generator<DetachedEffect, void, unknown> {
    const { id, seq } = this.claimChild("d");
    this.lastChildIdValue = id;
    const resolvedName = fnName === undefined ? id : fnName;
    const timeoutAt = (this.network.now?.() ?? Date.now()) + 7 * 24 * 60 * 60 * 1000; // 7 days
    const param = this.encodeArgs(args, id);

    const createReq: PromiseCreateData = {
      id,
      timeoutAt,
      param,
      tags: {
        ...this.argsTag(args),
        "workflow:scope": "global",
        "workflow:target": `nats://${deliverySubject(this.group, this.network)}`,
        "workflow:branch": id,
        "workflow:parent": this.corrId,
        "workflow:fn": resolvedName,
        "workflow:invoke": resolvedName,
        ...this.versionTags(version),
      },
    };

    const effect: DetachedEffect = {
      kind: "detached",
      id,
      seq,
      fnName: resolvedName,
      args,
      createReq,
    };

    yield effect;
  }

  /**
   * Version of a code change this run should follow. `latest` is a positive
   * integer and `0` means the code as it was before the change existed.
   * Never consumes a sequence number.
   *
   * Use with yield*:
   *   const v = yield* ctx.version("add-fraud-check", 1);
   */
  *version(changeId: string, latest: number): Generator<VersionEffect, number, unknown> {
    this.assertNotCanceled();
    if (!Number.isInteger(latest) || latest < 1) {
      throw new RangeError(`ctx.version("${changeId}"): latest must be a positive integer, got ${latest}`);
    }
    const id = `${this.corrId}.version.${changeId}`;

    const createReq: PromiseCreateData = {
      id,
      timeoutAt: Number.MAX_SAFE_INTEGER,
      param: { headers: {}, data: "" },
      tags: {
        "workflow:parent": this.corrId,
        "workflow:version": changeId,
      },
    };

    const effect: VersionEffect = {
      kind: "version",
      id,
      seq: this.sequenceState.value,
      changeId,
      latest,
      createReq,
    };

    const received = yield effect;
    return received as number;
  }

  /**
   * Wall-clock time as integer milliseconds since the Unix epoch, recorded on
   * first execution and returned unchanged on every replay.
   *
   *   const t = yield* ctx.now();
   */
  *now(): Generator<RecordedEffect, number, unknown> {
    this.assertNotCanceled();
    return (yield this.recorded("now", NOW_NAME)) as number;
  }

  /**
   * A float in [0, 1), recorded on first execution and returned unchanged on
   * every replay.
   *
   *   const r = yield* ctx.random();
   */
  *random(): Generator<RecordedEffect, number, unknown> {
    this.assertNotCanceled();
    return (yield this.recorded("random", RANDOM_NAME)) as number;
  }

  /**
   * A canonical lowercase version 4 UUID string, recorded on first execution
   * and returned unchanged on every replay.
   *
   *   const id = yield* ctx.uuid();
   */
  *uuid(): Generator<RecordedEffect, string, unknown> {
    this.assertNotCanceled();
    return (yield this.recorded("uuid", UUID_NAME)) as string;
  }

  // ---- Internal helpers ----

  private recorded(kind: "now" | "random" | "uuid", fnName: string): RecordedEffect {
    const { id, seq } = this.claimChild();
    const createReq: PromiseCreateData = {
      id,
      timeoutAt: this.parentTimeout,
      param: { headers: {}, data: "" },
      tags: {
        "workflow:scope": "local",
        "workflow:branch": this.corrId,
        "workflow:parent": this.corrId,
        "workflow:fn": fnName,
      },
    };
    return { kind, id, seq, fnName, createReq };
  }

  private claimChild(prefix = ""): { id: string; seq: number } {
    const seq = this.sequenceState.value++;
    return { id: `${this.corrId}.${prefix}${seq}`, seq };
  }

  private argsTag(args: unknown[]): Record<string, string> {
    if (this.codec.protected === true) return {};
    const digest = digestArgs(args);
    return digest === undefined ? {} : { [ARGS_TAG]: digest };
  }

  private encodeArgs(args: unknown[], promiseId: string): Value {
    if (this.codec.protected === true) {
      return deferredValue(args, "param", true);
    }
    return this.codec.encode(args);
  }

  private versionTags(version: string | undefined): Record<string, string> {
    if (version === undefined) return {};
    validateFunctionVersion(version);
    return { "workflow:fn-version": version };
  }

  /**
   * Declares and runs a durable compensation plan for this run.
   *
   * The plan is persisted before any action runs. Completed actions replay
   * from the engine record and never execute again. The result exposes the
   * current phase, an open intervention, or a recorded operator resolution.
   */
  *compensate(
    plan: CompensationPlanLike,
    options: CompensateOptions,
  ): Generator<CompensationEffect, CompensationRunResult, unknown> {
    this.assertNotCanceled();
    if (options === undefined || options === null) {
      throw new TypeError("ctx.compensate() requires the original failure");
    }
    if (options.originalFailure === undefined && options.failure === undefined) {
      throw new TypeError("ctx.compensate() requires failure or originalFailure");
    }
    const actions: readonly ResolvedCompensationAction[] =
      plan instanceof CompensationPlan
        ? plan.resolve(this.corrId)
        : CompensationPlan.from(plan).resolve(this.corrId);
    if (actions.length === 0) {
      throw new TypeError(
        "ctx.compensate() requires at least one action; with nothing " +
          "to undo, raise the original failure instead",
      );
    }
    const failureChildId = options.failureChildId ?? this.lastChildIdValue;
    const effect: CompensationEffect = {
      kind: "compensation",
      runId: this.corrId,
      actions,
      options: {
        ...options,
        ...(failureChildId !== undefined ? { failureChildId } : {}),
      },
      parentTimeout: this.parentTimeout,
    };
    return (yield effect) as CompensationRunResult;
  }

  /** Alias for compensate(). */
  *compensation(
    plan: CompensationPlanLike,
    options: CompensateOptions,
  ): Generator<CompensationEffect, CompensationRunResult, unknown> {
    return yield* this.compensate(plan, options);
  }

}
