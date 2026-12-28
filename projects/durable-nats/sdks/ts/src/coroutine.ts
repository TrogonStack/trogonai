/**
 * Durable coroutine engine.
 *
 * User functions are JavaScript generators:
 *
 *   function* myFn(ctx, ...args) {
 *     const a = yield* ctx.run(childFn, x);
 *     return a + 1;
 *   }
 *
 * The engine:
 *   1. Runs the generator, intercepting each yielded Effect.
 *   2. For local runs: executes child inline, settles its promise, feeds value back.
 *   3. For remote/sleep: creates promise+task on the server, suspends when pending.
 *   4. On resume (replay): fetches settled child promises by deterministic ID,
 *      replays without re-executing.
 *   5. Structured concurrency: flushes all in-flight local work before suspending.
 */

import { randomUUID } from "node:crypto";
import { deliverySubject, type Network } from "./network.js";
import {
  decodeWithCodec,
  encodeFailureWithCodec,
  encodeWithCodec,
  isProtectedCodec,
  MATERIALIZED_CODEC_VALUE,
  materializeCreateParam,
  type Codec,
} from "./codec.js";
import type {
  DurablePromise,
  Value,
  RequestEnvelope,
  PromiseCreateData,
  PromiseSettleData,
  Task,
  TaskAcquireData,
  TaskCreateData,
  TaskCreateResponse,
  TaskSuspendData,
} from "./wire.js";
import { JOURNAL_LIMIT, VERSION } from "./wire.js";
import type {
  SignalBindData,
  SignalBindResponseData,
  SignalReceiveData,
  SignalReceiveResponseData,
} from "./wire.js";
import {
  decodeSignalReceiveResultAsync,
  normalizeSignalReceiveData,
} from "./signals.js";
import {
  ERROR_HEADER,
  type ErrorKind,
  isEmptyValue,
  isLifecycleSettlement,
  protocolAllowsEmptyValue,
} from "./protection.js";
import { EXTERNAL_WAIT_TAG, EXTERNAL_WAIT_TIMEOUT_AT } from "./waits.js";
import type { RetryPolicy } from "./retry.js";
import { Never } from "./retry.js";
import type { FunctionRegistry, RegisteredFn } from "./registry.js";
import type { TraceCollector } from "./trace.js";
import { noOpTrace } from "./trace.js";
import {
  InterruptedError,
  EngineIncompatibleError,
  NondeterminismError,
  VersionMarkerError,
  JournalLoadError,
  InfrastructureError,
  identitiesConflict,
  isNotFound,
  isInfrastructureError,
  statusOf,
  isLeaseConflict,
  LeaseLostError,
  TaskCreateError,
  ValueDecodeError,
  ProtectedFailureError,
  WorkflowInputValidationError,
  decodeStoredValueAsync,
  invalidInputFailureValue,
  isProtectedFailure,
  isReleasable,
  identityOf,
  digestArgs,
  payloadTooLargeFromValue,
  payloadTooLargeFromProtectedFailure,
  RETURNED,
  ARGS_TAG,
  interruptedValue,
  isInterruptedValue,
  isUnrecognizedReply,
  mapCancellationError,
  ParentCanceledError,
  CompensationError,
  UnsupportedEnvelope,
  isProtectionError,
} from "./errors.js";
import type { ContextCancellation } from "./cancellation.js";
import {
  COMPENSATION_CAPABILITY,
  CompensationActionUnknownError,
  CompensationNamespace,
  compensationChildId,
  compensationUnknownFailure,
  compensationUnknownFromFailure,
  compensationUnknownEvidence,
  compensationUnknownValue,
  compensationRunResult,
  isCompensationUnknownValue,
  type CompensateOptions,
  type CompensationAction,
  type CompensationActionDefinition,
  type CompensationActionOutcome,
  type CompensationFailureInput,
  type CompensationReadResult,
  type CompensationRunResult,
  type ResolvedCompensationAction,
} from "./compensation.js";
import { validateWorkflowInput } from "./definition.js";
import type { ReplayCall, ReplayCallKind, StoredOutcome } from "./replay.js";
import { isPromiseRecord } from "./reply.js";

// ---------------------------------------------------------------------------
// Effect discriminated union: what the Context methods yield.
// ---------------------------------------------------------------------------

export type Effect =
  | RunEffect
  | BeginRunEffect
  | RpcEffect
  | BeginRpcEffect
  | AwaitFutureEffect
  | SleepEffect
  | DetachedEffect
  | VersionEffect
  | RecordedEffect
  | RaceEffect
  | SignalBindEffect
  | SignalReceiveEffect
  | CompensationEffect;

/** ctx.compensate(): durable plan declaration and action execution. */
export interface CompensationEffect {
  kind: "compensation";
  runId: string;
  actions: readonly ResolvedCompensationAction[];
  options: CompensateOptions;
  /** Parent timeout used by each reserved action child. */
  parentTimeout: number;
}

/** ctx.signalBind(): non-consuming generation handoff for a signal inbox. */
export interface SignalBindEffect {
  kind: "signal-bind";
  inbox: string;
  generation: number;
  seq?: undefined;
}

/** ctx.signalReceive(): consume one message or suspend the task while waiting. */
export interface SignalReceiveEffect {
  kind: "signal-receive";
  inbox: string;
  signal: string;
  generation?: number;
  cursor?: number;
  wait: boolean;
  seq?: undefined;
}

/** Engine capability required by race and timed wait. */
export const SETTLEMENT_SEQUENCE_CAPABILITY = "promise.settlement_sequence.v1";

/** Reserved identity name for the journaled race choice child. */
export const RACE_CHOICE_NAME = "durable-nats:race";

/** Effects a race branch may contribute. Each consumes at most one sequence position. */
export type RaceBranchEffect = RunEffect | RpcEffect | SleepEffect;

/** The journaled record of one race outcome. */
export interface RaceChoiceEffect {
  kind: "race-choice";
  id: string;
  seq: number;
  fnName: string;
  createReq: PromiseCreateData;
}

/** A deterministic first-settlement-wins choice over child, timer, and external branches. */
export interface RaceEffect {
  kind: "race";
  /** The choice child ID, also used as the replay frontier when no choice exists. */
  id: string;
  /** Highest sequence position claimed by the choice and its child-producing branches. */
  seq: number;
  choice: RaceChoiceEffect;
  branches: readonly RaceBranchEffect[];
  /** Public races reject branches whose timeout is not a finite epoch-ms value. */
  requireFiniteTimeouts: boolean;
}

/** Typed result of a race. The winning branch's rejection is thrown instead. */
export interface RaceResult<T> {
  /** Zero-based index of the winning branch. */
  readonly index: number;
  /** Promise ID of the winning branch. */
  readonly promiseId: string;
  /** Value of the winning branch. */
  readonly value: T;
}

/** Result of a timed wait: the awaited branch won, or the timer did. */
export type TimedWaitResult<T> =
  | { readonly kind: "resolved"; readonly value: T }
  | { readonly kind: "timedOut" };

/** ctx.now(), ctx.random() and ctx.uuid(): a value journaled as an inline child promise. */
export interface RecordedEffect {
  kind: "now" | "random" | "uuid";
  id: string;
  /** Sequence number claimed by the call. */
  seq: number;
  /** Reserved identity name, `durable-nats:now`, `durable-nats:random` or `durable-nats:uuid`. */
  fnName: string;
  createReq: PromiseCreateData;
}

export interface VersionEffect {
  kind: "version";
  /** Marker promise ID, `<parent>.version.<changeId>`. */
  id: string;
  /** Sequence position at the time of the call; the call does not consume it. */
  seq: number;
  changeId: string;
  latest: number;
  createReq: PromiseCreateData;
}

export interface RunEffect {
  kind: "run";
  /** Deterministic child ID, set by the Context. */
  id: string;
  /** Sequence number claimed by the call. */
  seq: number;
  fn: (...args: unknown[]) => unknown;
  fnName: string;
  args: unknown[];
  /** Promise.create request to send to the server. */
  createReq: PromiseCreateData;
}

export interface RpcEffect {
  kind: "rpc";
  id: string;
  /** Sequence number claimed by the call. */
  seq: number;
  fnName: string;
  args: unknown[];
  createReq: PromiseCreateData;
}

export interface BeginRpcEffect {
  kind: "begin-rpc";
  seq: number;
  call: RpcEffect;
}

export interface AwaitFutureEffect {
  kind: "await-future";
  seq?: undefined;
  future: Pick<Future<unknown>, "id" | "promise">;
}

export interface SleepEffect {
  kind: "sleep";
  id: string;
  /** Sequence number claimed by the call; absent for effects built outside Context. */
  seq?: number;
  /** Absolute epoch ms when the sleep should expire. */
  until: number;
  createReq: PromiseCreateData;
}

export interface DetachedEffect {
  kind: "detached";
  id: string;
  /** Sequence number claimed by the call. */
  seq: number;
  fnName: string;
  args: unknown[];
  createReq: PromiseCreateData;
}

/**
 * beginRun: fan-out local child. Like RunEffect, but the generator receives
 * a Future<T> sentinel immediately so it can continue without blocking. The
 * engine queues execution in pendingWork and flushes concurrently when the
 * generator returns or suspends.
 */
export interface BeginRunEffect {
  kind: "begin-run";
  /** Deterministic child ID. */
  id: string;
  /** Sequence number claimed by the call. */
  seq: number;
  fn: (...args: unknown[]) => unknown;
  fnName: string;
  args: unknown[];
  createReq: PromiseCreateData;
}

/**
 * Future<T>: proxy returned by ctx.beginStep() and ctx.beginRpc().
 *
 * The coroutine receives this as the yielded value. It can be awaited later
 * via `yield* ctx.awaitFuture(future)`. Return also joins outstanding children.
 * The id matches the deterministic child promise ID.
 */
export class Future<T> {
  readonly kind = "future" as const;
  /** Promise resolves/rejects when the child settles. */
  readonly promise: Promise<T>;
  private resolve!: (v: T) => void;
  private reject!: (e: unknown) => void;

  constructor(public readonly id: string) {
    this.promise = new Promise<T>((res, rej) => {
      this.resolve = res;
      this.reject = rej;
    });
  }

  /** Called by the engine when the child completes. */
  _settle(value: T): void {
    this.resolve(value);
  }

  /** Called by the engine when the child errors. */
  _fail(err: unknown): void {
    this.reject(err);
  }
}

// ---------------------------------------------------------------------------
// Results returned to the worker.
// ---------------------------------------------------------------------------

export type CoroutineResult =
  | {
      type: "done";
      value: unknown;
      /** The compensation engine already settled the root. */
      settledByCompensation?: boolean;
    }
  | {
      type: "error";
      error: unknown;
      /** The compensation engine already settled the root. */
      settledByCompensation?: boolean;
    }
  | {
      type: "suspended";
      awaiting: string[];
      /** The engine already suspended the task; the worker must not send task.suspend. */
      alreadySuspended?: boolean;
    };

// ---------------------------------------------------------------------------
// Coroutine engine.
// ---------------------------------------------------------------------------

export interface CoroutineOptions {
  /** Network for server interactions. */
  network: Network;
  /** Codec for encode/decode. */
  codec: Codec;
  /** Worker process ID (for task.create). */
  pid: string;
  /** Task lease TTL ms. */
  ttl: number;
  /** Worker group (for task target). */
  group: string;
  /** Function registry for local dispatch. */
  registry: FunctionRegistry;
  /** Owning workflow task for signal inbox operations. Defaults to the run id. */
  taskId?: string;
  /** Acquisition version of the owning task. Required for a waiting receive. */
  taskVersion?: number;
  /** Preloaded child promises (from task.acquire response). */
  preload?: DurablePromise[];
  /**
   * Settled values the worker already decoded for this preload list, by
   * promise id. A child that was pending at preload has no entry, so a value
   * it gains later is still decoded when read.
   */
  preloaded?: ReadonlyMap<string, unknown>;
  /** Trace collector for observability. Defaults to no-op. */
  trace?: TraceCollector;
  /** Replay mode: nothing is written and every call is reported to the observer. */
  replay?: ReplayObserver;
  /** Engine capabilities observed during admission. */
  capabilities?: ReadonlySet<string>;
  /** Resolves engine capabilities when admission did not discover them. */
  discoverCapabilities?: () => Promise<ReadonlySet<string> | undefined>;
  /** Internal worker hook for bounded replay measurements. */
  observeReplay?: ((observation: ReplayObservation) => void) | undefined;
  /** Cancellation observation shared with child contexts. */
  cancellation?: ContextCancellation | undefined;
  /** Called when a child or marker create is fenced by a canceled parent. */
  onParentCanceled?: ((parentId: string) => void) | undefined;
}

export interface ReplayObserver {
  record(call: ReplayCall): void;
}

export interface ReplayObservation {
  readonly recordedSteps: number;
  readonly matched: boolean;
}

export type ReplayHaltReason =
  | { type: "new-effect"; childId: string }
  | { type: "frontier"; childId: string };

/** Thrown by the engine in replay mode when a call would write or wait. */
export class ReplayHalt extends Error {
  constructor(readonly reason: ReplayHaltReason) {
    super(`replay halted: ${reason.type} at ${reason.childId}`);
    this.name = "ReplayHalt";
  }
}

/** Promises of a parent's journal, in sequence order. */
export interface Journal {
  /** Number of children found before the first sequence position with no child. */
  length: number;
  ids: ReadonlySet<string>;
}

/** Load contiguous children, probing the detached ID at each gap. */
export async function loadJournal(
  parentId: string,
  network: Network,
  cache: Map<string, DurablePromise>,
  codec?: Codec,
): Promise<Journal> {
  const ids = new Set<string>();
  let batch = true;
  for (let seq = 0; ; ) {
    let pageSize = 0;
    let complete = false;
    for (const id of [`${parentId}.${seq}`, `${parentId}.d${seq}`]) {
      let page: PromisePage | undefined;
      try {
        const cached = cache.get(id);
        if (cached) {
          // Consume one preloaded position, then page from the first cache miss.
          page = { promise: cached };
        } else if (batch) {
          try {
            page = await fetchPromisePageStrict(id, network, JOURNAL_LIMIT);
          } catch (err) {
            // Older Connect servers reject the unknown journalLimit field.
            if (statusOf(err) !== 400) throw err;
            batch = false;
            page = await fetchPromisePageStrict(id, network);
          }
        } else {
          page = await fetchPromisePageStrict(id, network);
        }
      } catch (err) {
        if (isUnrecognizedReply(err) || isProtectionError(err)) throw err;
        if (statusOf(err) !== undefined && !isInfrastructureError(err)) throw err;
        throw new JournalLoadError(id, err);
      }
      if (page) {
        const { promise, journalTail: tail = [] } = page;
        if (!promise || !isPromiseRecord(promise) || promise.id !== id ||
            !Array.isArray(tail) || tail.length >= JOURNAL_LIMIT) {
          throw new JournalLoadError(id, new Error("invalid journal page"));
        }
        for (const [offset, child] of tail.entries()) {
          const expected = seq + offset + 1;
          if (!isPromiseRecord(child) ||
              (child.id !== `${parentId}.${expected}` && child.id !== `${parentId}.d${expected}`)) {
            throw new JournalLoadError(id, new Error(`invalid journal child at position ${expected}`));
          }
        }
        // Validate the entire page before exposing any of it to replay.
        const children = [promise, ...tail];
        try {
          for (const child of children) codec?.validateTags?.(child.tags);
        } catch (err) {
          if (isProtectionError(err)) throw err;
          throw new JournalLoadError(id, err);
        }
        pageSize = children.length;
        // A missing flag still leaves the whole page usable. Older servers can
        // trim the tail to fit a broker limit but leave the flag set.
        complete = page.journalComplete === true && tail.length > 0;
        for (const child of children) {
          cache.set(child.id, child);
          ids.add(child.id);
        }
        break;
      }
    }
    if (pageSize === 0 || complete) break;
    seq += pageSize;
  }
  return { length: ids.size, ids };
}

interface PromisePage {
  promise?: DurablePromise;
  journalTail?: DurablePromise[];
  journalComplete?: boolean;
}

async function fetchPromisePageStrict(
  id: string,
  network: Network,
  journalLimit?: number,
): Promise<PromisePage | undefined> {
  const getEnv: RequestEnvelope<{ id: string; journalLimit?: number }> = {
    kind: "promise.get",
    head: { corrId: "", version: "" },
    data: journalLimit === undefined ? { id } : { id, journalLimit },
  };
  try {
    const resp = await network.send<
      { id: string; journalLimit?: number },
      { promise: DurablePromise; journalTail?: DurablePromise[]; journalComplete?: boolean }
    >(getEnv);
    return resp.data;
  } catch (err) {
    if (isNotFound(err)) return undefined;
    throw err;
  }
}

async function fetchPromiseStrict(id: string, network: Network): Promise<DurablePromise | undefined> {
  return (await fetchPromisePageStrict(id, network))?.promise;
}

async function createMarker(
  createReq: PromiseCreateData,
  opts: CoroutineOptions,
  cache: Map<string, DurablePromise>,
): Promise<void> {
  if (cache.has(createReq.id)) return;
  const promise = await sendPromiseCreate(createReq, opts);
  cache.set(createReq.id, promise);
}

async function settleMarker(
  id: string,
  value: number | string,
  opts: CoroutineOptions,
  cache: Map<string, DurablePromise>,
): Promise<DurablePromise | undefined> {
  const encoded = await encodeWithCodec(opts.codec, value, {
    promiseId: id,
    field: "value",
    outcome: "resolved",
  });
  const resp = await opts.network.send<PromiseSettleData, { promise: DurablePromise }>({
    kind: "promise.settle",
    head: { corrId: "", version: "" },
    data: { id, state: "resolved", value: encoded },
  });
  const settled = resp.data?.promise;
  if (settled) cache.set(id, settled);
  return settled;
}

async function fetchPromise(id: string, network: Network): Promise<DurablePromise | undefined> {
  const getEnv: RequestEnvelope<{ id: string }> = {
    kind: "promise.get",
    head: { corrId: "", version: "" },
    data: { id },
  };
  try {
    const resp = await network.send<{ id: string }, { promise: DurablePromise }>(getEnv);
    return resp.data.promise;
  } catch (err) {
    if (isNotFound(err)) return undefined;
    throw err;
  }
}

/**
 * Runs a generator function to completion or until it must suspend.
 *
 * @param promiseId  - The ID of the promise/task being executed (parent context ID).
 * @param gen        - The generator returned by calling the user function.
 * @param opts       - Engine options.
 * @returns CoroutineResult
 */
export function runCoroutine(
  promiseId: string,
  gen: Generator<Effect, unknown, unknown>,
  opts: CoroutineOptions,
): Promise<CoroutineResult> {
  return runCoroutineWithRegistration(promiseId, gen, opts, undefined);
}

/** @internal Only the inline client starts a registered handler without a worker lease. */
export async function runCoroutineWithRegistration(
  promiseId: string,
  gen: Generator<Effect, unknown, unknown>,
  opts: CoroutineOptions,
  registered: RegisteredFn | undefined,
): Promise<CoroutineResult> {
  const trace = opts.trace ?? noOpTrace;
  let replayedSteps = 0;
  let replayMatched = true;
  let replayObserved = false;
  let onReplayStep: (() => void) | undefined;
  if (opts.observeReplay !== undefined) {
    onReplayStep = () => {
      replayedSteps++;
    };
  }

  // Build a cache from preloaded promises.
  const cache = new Map<string, DurablePromise>();
  for (const p of opts.preload ?? []) {
    cache.set(p.id, p);
  }
  const journal = await loadJournal(promiseId, opts.network, cache, opts.codec);
  if (opts.observeReplay !== undefined) {
    replayObserved = journal.length > 0;
  }

  const pendingWork = new Map<AwaitFutureEffect["future"], Promise<CoroutineResult>>();
  const joins = new WeakMap<AwaitFutureEffect["future"], Promise<CoroutineResult>>();

  function trackFuture(id: string, execution: Promise<CoroutineResult>): Future<unknown> {
    const future = new Future<unknown>(id);
    // A child can fail while the generator is still dispatching other children.
    void future.promise.catch(() => {});
    void execution.then((result) => {
      if (result.type === "done") future._settle(result.value);
      if (result.type === "error") future._fail(result.error);
    }, (error) => future._fail(error));
    pendingWork.set(future, execution);
    joins.set(future, execution);
    return future;
  }

  async function suspend(awaiting: string[]): Promise<CoroutineResult> {
    const rest = await flushWork(pendingWork);
    const ids = dedupeIds([...awaiting, ...rest.suspended]);
    trace.suspend(promiseId, ids);
    return { type: "suspended", awaiting: ids };
  }

  let claimed = 0;

  trace.run(promiseId);

  try {
    try {
      return await drive();
    } catch (err) {
      if (err instanceof NondeterminismError) replayMatched = false;
      if (
        isUnrecognizedReply(err) ||
        isReleasable(err) ||
        isProtectionError(err) ||
        err instanceof ReplayHalt ||
        err instanceof ValueDecodeError
      ) {
        await Promise.allSettled(pendingWork.values());
        throw err;
      }
      if (opts.replay || !isInfrastructureError(err)) throw err;
      await Promise.allSettled(pendingWork.values());
      throw new InfrastructureError(promiseId, err);
    }
  } finally {
    if (replayObserved) {
      opts.observeReplay?.({
        recordedSteps: replayedSteps,
        matched: replayMatched,
      });
    }
  }

  async function claim(effect: ChildEffect, kind: ReplayCallKind): Promise<DurablePromise> {
    await materializeCreateParam(effect.createReq, opts.codec);
    if (!opts.replay) {
      const replayStep = journal.ids.has(effect.id) ? onReplayStep : undefined;
      return getOrCreatePromise(effect.id, effect.createReq, opts, cache, replayStep);
    }
    const existing = await getExistingPromise(effect.id, effect.createReq, opts, cache);
    const replayKind: ReplayCallKind =
      kind === "sleep" && effect.createReq.tags?.[EXTERNAL_WAIT_TAG] === "true"
        ? "external"
        : kind;
    opts.replay.record({
      seq: effect.seq ?? null,
      childId: effect.id,
      kind: replayKind,
      fnName: "fnName" in effect ? effect.fnName : undefined,
      stored: existing ? await storedOutcome(existing, opts) : { state: "absent" },
    });
    if (!existing) {
      throw new ReplayHalt({ type: "new-effect", childId: effect.id });
    }
    return existing;
  }

  function haltAtFrontier(childId: string): never {
    throw new ReplayHalt({ type: "frontier", childId });
  }

  async function interruptIfNeeded(
    effect: RunEffect | BeginRunEffect,
    childPromise: DurablePromise,
  ): Promise<InterruptedError | undefined> {
    if (opts.replay || childPromise.state !== "pending" || !journal.ids.has(effect.id)) {
      return undefined;
    }
    const registered = opts.registry.get(
      effect.fnName,
      effect.createReq.tags?.["workflow:fn-version"],
    );
    if (!registered || registered.idempotent || isGeneratorFunction(registered.fn)) {
      return undefined;
    }
    const interrupted = await encodeFailureWithCodec(
      opts.codec,
      new InterruptedError(effect.id),
      { promiseId: effect.id, field: "value", errorKind: "interrupted" },
      () => interruptedValue(),
    );
    await settleChildPromise(effect.id, "rejected", undefined, opts, cache, interrupted);
    return new InterruptedError(effect.id);
  }

  type RaceOutcome =
    | {
        type: "settled";
        result: RaceResult<unknown>;
        isError: boolean;
        error?: unknown;
      }
    | { type: "suspended"; awaiting: string[] };

  async function runRace(effect: RaceEffect): Promise<RaceOutcome> {
    await requireSettlementSequence(opts);
    if (effect.requireFiniteTimeouts) assertFiniteRaceBranches(effect.branches);

    const choice = await claim(effect.choice, "race");
    if (choice.state !== "pending" && choice.state !== "resolved") {
      throw new ValueDecodeError(
        choice.id,
        "value",
        new Error(`race choice settled as ${choice.state}`),
      );
    }
    const recorded = choice.state === "resolved" ? await decodeRaceChoice(choice, opts) : undefined;
    if (recorded !== undefined && (recorded.index < 0 || recorded.index >= effect.branches.length)) {
      throw new ValueDecodeError(
        choice.id,
        "value",
        new Error(`race choice names branch ${recorded.index} of ${effect.branches.length}`),
      );
    }

    // Every child-producing branch keeps its fixed sequence position, even
    // after a winner is already recorded.
    const branchPromises: DurablePromise[] = [];
    for (const branch of effect.branches) {
      branchPromises.push(await claim(branch, replayKindForBranch(branch)));
    }

    if (recorded !== undefined) {
      const winner = branchPromises[recorded.index]!;
      if (winner.id !== recorded.promiseId || winner.state === "pending") {
        throw new ValueDecodeError(
          choice.id,
          "value",
          new Error(`race choice names ${recorded.promiseId}, but the branch is ${winner.id} (${winner.state})`),
        );
      }
      if (!opts.replay) {
        await cleanupLosingTimers(effect, recorded.index, branchPromises, opts, cache);
      }
      const value = await decodeOutcome(winner, opts);
      const isError = winner.state !== "resolved";
      return {
        type: "settled",
        result: {
          index: recorded.index,
          promiseId: winner.id,
          value,
        },
        isError,
        ...(isError ? { error: value } : {}),
      };
    }

    if (opts.replay) haltAtFrontier(choice.id);

    const awaiting: string[] = [];

    // Start every remote child before waiting on any branch.
    for (let index = 0; index < effect.branches.length; index++) {
      const branch = effect.branches[index]!;
      if (branch.kind === "rpc" && branchPromises[index]!.state === "pending") {
        trace.rpc(branch.id);
        if (!isVersionedChild(branch.createReq)) {
          await createTask(branch.id, branch.createReq, opts);
        }
      }
    }

    // Local children execute inline. A suspended local child contributes the
    // external waits of its own subtree to the race's suspension set.
    for (let index = 0; index < effect.branches.length; index++) {
      const branch = effect.branches[index]!;
      const childPromise = branchPromises[index]!;
      if (branch.kind !== "run" || childPromise.state !== "pending") continue;
      const interrupted = await interruptIfNeeded(branch, childPromise);
      if (interrupted) {
        branchPromises[index] = cache.get(branch.id) ?? childPromise;
        continue;
      }
      trace.run(branch.id);
      const childResult = await executeLocalChild(branch, childPromise.timeoutAt, opts, cache);
      branchPromises[index] = cache.get(branch.id) ?? childPromise;
      if (childResult.type === "suspended") {
        awaiting.push(...childResult.awaiting);
      }
    }

    for (let index = 0; index < effect.branches.length; index++) {
      const branch = effect.branches[index]!;
      if (branchPromises[index]!.state !== "pending") continue;
      if (branch.kind === "rpc" || branch.kind === "sleep") {
        awaiting.push(branchPromises[index]!.id);
      }
    }

    const winnerIndex = selectSettlementWinner(branchPromises);
    if (winnerIndex !== undefined) {
      const winner = branchPromises[winnerIndex]!;
      const storedChoice = await settleRaceChoice(
        effect.choice,
        {
          v: 1,
          index: winnerIndex,
          promiseId: winner.id,
          externalIds: externalBranchIds(effect.branches),
        },
        opts,
        cache,
      );
      const stored = await decodeRaceChoice(storedChoice, opts);
      const recordedWinner = branchPromises[stored.index];
      if (recordedWinner === undefined || recordedWinner.id !== stored.promiseId) {
        throw new ValueDecodeError(
          storedChoice.id,
          "value",
          new Error(`race choice names ${stored.promiseId}, which is not a branch`),
        );
      }
      await cleanupLosingTimers(effect, stored.index, branchPromises, opts, cache);
      const value = await decodeOutcome(recordedWinner, opts);
      const isError = recordedWinner.state !== "resolved";
      return {
        type: "settled",
        result: {
          index: stored.index,
          promiseId: recordedWinner.id,
          value,
        },
        isError,
        ...(isError ? { error: value } : {}),
      };
    }

    const flushResult = await flushWork(pendingWork);
    const allAwaiting = dedupeIds([
      ...awaiting,
      ...flushResult.suspended,
    ]);
    if (allAwaiting.length === 0) {
      throw new Error(`race "${effect.id}" has no pending external branch to await`);
    }
    return { type: "suspended", awaiting: allAwaiting };
  }

  function assertJournalConsumed(): void {
    for (let position = claimed; position < journal.length; position++) {
      const id = [`${promiseId}.${position}`, `${promiseId}.d${position}`].find((childId) => journal.ids.has(childId));
      if (!id) return;
      const stored = identityOf(cache.get(id)?.tags);
      if (stored.kind === "unknown") continue;
      throw new NondeterminismError(id, stored, RETURNED, { kind: "unconsumed" });
    }
  }

  async function drive(): Promise<CoroutineResult> {
    let input: unknown = undefined;
    let isError = false;
    let settledByCompensation = false;

    while (true) {
      let iteration: IteratorResult<Effect, unknown>;
      try {
        iteration = isError
          ? gen.throw(input)
          : gen.next(input);
      } catch (err) {
        assertJournalConsumed();
        // Generator threw: flush and report error.
        await flushWork(pendingWork);
        trace.reject(promiseId, err);
        return {
          type: "error",
          error: err,
          ...(settledByCompensation ? { settledByCompensation: true } : {}),
        };
      }

      if (iteration.done) {
        assertJournalConsumed();
        const flushResult = await flushWork(pendingWork);
        if (flushResult.suspended.length > 0) {
          const allAwaiting = dedupeIds(flushResult.suspended);
          trace.suspend(promiseId, allAwaiting);
          return { type: "suspended", awaiting: allAwaiting };
        }
        if (flushResult.failure) {
          trace.reject(promiseId, flushResult.failure.error);
          return {
            type: "error",
            error: flushResult.failure.error,
            ...(settledByCompensation ? { settledByCompensation: true } : {}),
          };
        }
        trace.return(promiseId, iteration.value);
        return {
          type: "done",
          value: iteration.value,
          ...(settledByCompensation ? { settledByCompensation: true } : {}),
        };
      }

      const effect = iteration.value;
      if (
        effect.kind !== "version" &&
        effect.kind !== "compensation" &&
        effect.seq !== undefined
      ) {
        claimed = Math.max(claimed, effect.seq + 1);
      }

      // Reset for next iteration.
      isError = false;
      input = undefined;

      switch (effect.kind) {
        case "run": {
          // Local durable child, sequential execution.
          const childId = effect.id;
          trace.spawn(childId, effect.fnName, effect.args);
          const childPromise = await claim(effect, "step");

          if (childPromise.state !== "pending") {
            // Replay fast-path: child already settled.
            input = await decodeOutcome(childPromise, opts);
            isError = childPromise.state !== "resolved";
            continue;
          }

          if (opts.replay) haltAtFrontier(childId);

          const interrupted = await interruptIfNeeded(effect, childPromise);
          if (interrupted) {
            trace.reject(childId, interrupted);
            input = interrupted;
            isError = true;
            continue;
          }

          // Execute the child immediately (sequential local execution).
          trace.run(childId);
          const childResult = await executeLocalChild(effect, childPromise.timeoutAt, opts, cache);

          if (childResult.type === "suspended") {
            // Child generator suspended (has remote dependencies).
            // Propagate suspension upward.
            return suspend(childResult.awaiting);
          }

          if (childResult.type === "error") {
            trace.reject(childId, childResult.error);
            input = childResult.error;
            isError = true;
          } else {
            trace.return(childId, childResult.value);
            input = childResult.value;
            isError = false;
          }
          continue;
        }

        case "begin-run": {
          const childId = effect.id;
          trace.spawn(childId, effect.fnName, effect.args);
          const child = await claim(effect, "step");
          if (child.state !== "pending") {
            const value = await decodeOutcome(child, opts);
            if (child.state === "resolved") {
              input = trackFuture(child.id, Promise.resolve({ type: "done", value }));
              isError = false;
            } else {
              input = value;
              isError = true;
            }
            continue;
          }
          if (opts.replay) haltAtFrontier(childId);
          const interrupted = await interruptIfNeeded(effect, child);
          if (interrupted) {
            trace.reject(childId, interrupted);
            input = trackFuture(childId, Promise.resolve({ type: "error", error: interrupted }));
            continue;
          }
          trace.run(childId);
          input = trackFuture(childId, executeLocalChild(
            { ...effect, kind: "run" }, child.timeoutAt, opts, cache,
          ).then((result) => {
            if (result.type === "done") trace.return(childId, result.value);
            if (result.type === "error") trace.reject(childId, result.error);
            return result;
          }));
          continue;
        }

        case "await-future": {
          const execution = joins.get(effect.future);
          if (!execution) {
            input = new TypeError("ctx.awaitFuture() requires a future created by this generator attempt");
            isError = true;
            continue;
          }
          const result = await execution;
          pendingWork.delete(effect.future);
          if (result.type === "suspended") return suspend(result.awaiting);
          isError = result.type === "error";
          input = result.type === "error" ? result.error : result.value;
          continue;
        }

        case "begin-rpc": {
          const { call } = effect;
          const child = await claim(call, "rpc");
          if (child.state !== "pending") {
            const value = await decodeOutcome(child, opts);
            if (child.state === "resolved") {
              input = trackFuture(child.id, Promise.resolve({ type: "done", value }));
              isError = false;
            } else {
              input = value;
              isError = true;
            }
            continue;
          }
          if (opts.replay) haltAtFrontier(call.id);
          trace.rpc(call.id);
          if (!isVersionedChild(call.createReq)) await createTask(call.id, call.createReq, opts);
          input = trackFuture(call.id, Promise.resolve({ type: "suspended", awaiting: [call.id] }));
          continue;
        }

        case "rpc":
        case "sleep": {
          // Remote: create promise+task on server, then suspend.
          const childId = effect.id;
          const childPromise = await claim(effect, effect.kind);

          if (effect.createReq.tags?.[EXTERNAL_WAIT_TAG] === "true" && childPromise.tags[EXTERNAL_WAIT_TAG] !== "true") {
            input = new Error(`promise "${childId}" is not an external wait`);
            isError = true;
            continue;
          }

          if (childPromise.state !== "pending") {
            // Already settled (replay).
            input = await decodeOutcome(childPromise, opts);
            isError = childPromise.state !== "resolved";
            continue;
          }

          if (opts.replay) haltAtFrontier(childId);

          // For sleep: the promise IS the timer (no task needed).
          // For rpc: create the task on the remote target.
          if (effect.kind === "rpc") {
            trace.rpc(childId);
            if (!isVersionedChild(effect.createReq)) {
              await createTask(childId, effect.createReq, opts);
            }
          }

          return suspend([childId]);
        }

        case "race": {
          const outcome = await runRace(effect);
          if (outcome.type === "suspended") {
            trace.suspend(promiseId, outcome.awaiting);
            return { type: "suspended", awaiting: outcome.awaiting };
          }
          input = outcome.isError ? outcome.error : outcome.result;
          isError = outcome.isError;
          continue;
        }

        case "detached": {
          // Fire-and-forget: create remote task but don't await.
          const childId = effect.id;
          trace.spawn(childId, effect.fnName, effect.args);
          await claim(effect, "detached");
          // Create task if the promise is still pending.
          const childP = cache.get(childId);
          if (
            !opts.replay &&
            childP &&
            childP.state === "pending" &&
            !isVersionedChild(effect.createReq)
          ) {
            await createTask(childId, effect.createReq, opts);
          }
          // Feed undefined back, caller doesn't await.
          input = undefined;
          continue;
        }

        case "version": {
          input = await decideVersion(effect, journal, opts, cache);
          continue;
        }

        case "signal-bind": {
          const taskId = opts.taskId ?? promiseId;
          if (opts.replay) {
            const childId = `${taskId}/signal.bind/${effect.inbox}/${effect.generation}`;
            opts.replay.record({
              seq: null,
              childId,
              kind: "signal-bind",
              fnName: undefined,
              stored: { state: "absent" },
            });
            throw new ReplayHalt({ type: "new-effect", childId });
          }
          const data: SignalBindData = {
            inbox: effect.inbox,
            generation: effect.generation,
            taskId,
          };
          const resp = await opts.network.send<SignalBindData, SignalBindResponseData>({
            kind: "signal.bind",
            head: { corrId: "", version: "" },
            data,
          });
          input = {
            inbox: typeof resp.data?.inbox === "string" ? resp.data.inbox : effect.inbox,
            activeGeneration: Number(resp.data?.activeGeneration ?? 0),
            taskId: typeof resp.data?.taskId === "string" ? resp.data.taskId : taskId,
          };
          continue;
        }

        case "signal-receive": {
          const taskId = opts.taskId ?? promiseId;
          if (opts.replay) {
            const childId = `${taskId}/signal.receive/${effect.inbox}/${effect.signal}`;
            opts.replay.record({
              seq: null,
              childId,
              kind: "signal-receive",
              fnName: undefined,
              stored: { state: "absent" },
            });
            throw new ReplayHalt({ type: "new-effect", childId });
          }
          if (effect.wait && opts.taskVersion === undefined) {
            throw new Error(
              "ctx.signalReceive({ wait: true }) requires a worker task context",
            );
          }
          const data: SignalReceiveData = {
            inbox: effect.inbox,
            signal: effect.signal,
            taskId,
            ...(effect.wait && opts.taskVersion !== undefined
              ? { version: opts.taskVersion }
              : {}),
            ...(effect.generation !== undefined
              ? { generation: effect.generation }
              : {}),
            ...(effect.cursor !== undefined ? { cursor: effect.cursor } : {}),
            wait: effect.wait,
          };
          const resp = await opts.network.send<
            SignalReceiveData,
            SignalReceiveResponseData
          >({
            kind: "signal.receive",
            head: { corrId: "", version: "" },
            data,
          });
          const normalized = normalizeSignalReceiveData(
            resp.data as unknown as Record<string, unknown>,
          );
          if (normalized.waiting) {
            trace.suspend(promiseId, []);
            return { type: "suspended", awaiting: [], alreadySuspended: true };
          }
          input = opts.codec.protected === true
            ? await decodeSignalReceiveResultAsync(opts.codec, normalized)
            : normalized;
          continue;
        }

        case "now":
        case "random":
        case "uuid": {
          const childPromise = await claim(effect, effect.kind);
          if (opts.replay && childPromise.state !== "resolved") haltAtFrontier(effect.id);
          input = await decideRecorded(effect, childPromise, opts, cache);
          continue;
        }

        case "compensation": {
          try {
            const outcome = await executeCompensationEffect(effect, opts, registered);
            if (outcome.type === "suspended") {
              trace.suspend(promiseId, outcome.awaiting);
              return { type: "suspended", awaiting: outcome.awaiting };
            }
            input = outcome.result;
            if (outcome.result.record.outcome !== undefined) {
              settledByCompensation = true;
            }
          } catch (error) {
            if (
              error instanceof EngineIncompatibleError ||
              error instanceof CompensationError
            ) {
              input = error;
              isError = true;
              continue;
            }
            throw error;
          }
          continue;
        }

        default: {
          const _exhaustive: never = effect;
          void _exhaustive;
          input = undefined;
          continue;
        }
      }
    }
  }
}

type ChildEffect =
  | RunEffect
  | BeginRunEffect
  | RpcEffect
  | SleepEffect
  | DetachedEffect
  | RecordedEffect
  | RaceChoiceEffect;

interface RaceChoiceRecord {
  v: 1;
  index: number;
  promiseId: string;
  externalIds: string[];
}

function replayKindForBranch(branch: RaceBranchEffect): ReplayCallKind {
  switch (branch.kind) {
    case "run":
      return "step";
    case "rpc":
      return "rpc";
    case "sleep":
      return "sleep";
  }
}

function dedupeIds(ids: readonly string[]): string[] {
  return [...new Set(ids)];
}

function externalBranchIds(branches: readonly RaceBranchEffect[]): string[] {
  return branches
    .filter((branch) => branch.createReq.tags?.[EXTERNAL_WAIT_TAG] === "true")
    .map((branch) => branch.id);
}

function assertFiniteRaceBranches(branches: readonly RaceBranchEffect[]): void {
  for (const branch of branches) {
    const timeoutAt = branch.createReq.timeoutAt;
    if (!Number.isSafeInteger(timeoutAt) || timeoutAt < 0 || timeoutAt >= EXTERNAL_WAIT_TIMEOUT_AT) {
      throw new RangeError(
        `race branch "${branch.id}" has no finite timeout; every race branch needs one`,
      );
    }
  }
}

async function requireSettlementSequence(opts: CoroutineOptions): Promise<void> {
  if (opts.replay) return;

  const localCapabilities = (
    opts.network as { capabilities?: { promiseSettlementSequence?: unknown } }
  ).capabilities;
  if (localCapabilities && typeof localCapabilities.promiseSettlementSequence === "boolean") {
    if (localCapabilities.promiseSettlementSequence) return;
    throw missingSettlementSequence();
  }

  if (opts.capabilities?.has(SETTLEMENT_SEQUENCE_CAPABILITY)) return;
  if (opts.capabilities === undefined && opts.discoverCapabilities !== undefined) {
    const discovered = await opts.discoverCapabilities();
    if (discovered?.has(SETTLEMENT_SEQUENCE_CAPABILITY)) return;
  }
  throw missingSettlementSequence();
}

function missingSettlementSequence(): EngineIncompatibleError {
  return new EngineIncompatibleError(
    `race requires engine capability ${SETTLEMENT_SEQUENCE_CAPABILITY}`,
    { missingCapabilities: [SETTLEMENT_SEQUENCE_CAPABILITY] },
  );
}

function selectSettlementWinner(branches: readonly DurablePromise[]): number | undefined {
  let winner: number | undefined;
  let winnerSeq: number | undefined;
  for (let index = 0; index < branches.length; index++) {
    const branch = branches[index]!;
    if (branch.state === "pending") continue;
    if (branch.settlementSeq === undefined) {
      throw missingSettlementSequence();
    }
    if (winnerSeq === undefined || branch.settlementSeq < winnerSeq) {
      winner = index;
      winnerSeq = branch.settlementSeq;
    }
  }
  return winner;
}

async function decodeRaceChoice(
  promise: DurablePromise,
  opts: CoroutineOptions,
): Promise<RaceChoiceRecord> {
  const value = await decodeStoredValueAsync(opts.codec, promise.value, promise.id, "value", {
    outcome: "resolved",
  });
  const invalid = (detail: string): ValueDecodeError =>
    new ValueDecodeError(promise.id, "value", new Error(detail));
  if (typeof value !== "object" || value === null) {
    throw invalid("race choice value is not an object");
  }
  const record = value as Partial<RaceChoiceRecord>;
  if (record.v !== 1) throw invalid("race choice has an unsupported version");
  if (!Number.isInteger(record.index) || (record.index as number) < 0) {
    throw invalid("race choice has an invalid branch index");
  }
  if (typeof record.promiseId !== "string" || record.promiseId.length === 0) {
    throw invalid("race choice has an invalid winning promise ID");
  }
  if (
    !Array.isArray(record.externalIds) ||
    !record.externalIds.every((id) => typeof id === "string")
  ) {
    throw invalid("race choice has invalid external wait IDs");
  }
  return record as RaceChoiceRecord;
}

async function settleRaceChoice(
  choice: RaceChoiceEffect,
  record: RaceChoiceRecord,
  opts: CoroutineOptions,
  cache: Map<string, DurablePromise>,
): Promise<DurablePromise> {
  const encoded = await encodeWithCodec(opts.codec, record, {
    promiseId: choice.id,
    field: "value",
    outcome: "resolved",
  });
  const data: PromiseSettleData = {
    id: choice.id,
    state: "resolved",
    value: encoded,
  };
  const env: RequestEnvelope<PromiseSettleData> = {
    kind: "promise.settle",
    head: { corrId: "", version: "" },
    data,
  };
  const resp = await opts.network.send<PromiseSettleData, { promise: DurablePromise }>(env);
  const settled = resp.data.promise;
  cache.set(choice.id, settled);
  return settled;
}

async function cleanupLosingTimers(
  effect: RaceEffect,
  winnerIndex: number,
  branchPromises: readonly DurablePromise[],
  opts: CoroutineOptions,
  cache: Map<string, DurablePromise>,
): Promise<void> {
  for (let index = 0; index < effect.branches.length; index++) {
    if (index === winnerIndex) continue;
    const branch = effect.branches[index]!;
    if (branch.kind !== "sleep") continue;
    if (branch.createReq.tags?.["workflow:timer"] !== "true") continue;
    if (branchPromises[index]?.state !== "pending") continue;
    const data: PromiseSettleData = {
      id: branch.id,
      state: "resolved",
      value: {},
    };
    const env: RequestEnvelope<PromiseSettleData> = {
      kind: "promise.settle",
      head: { corrId: "", version: "" },
      data,
    };
    const resp = await opts.network.send<PromiseSettleData, { promise: DurablePromise }>(env);
    if (resp.data?.promise) cache.set(branch.id, resp.data.promise);
  }
}

async function decideRecorded(
  effect: RecordedEffect,
  existing: DurablePromise,
  opts: CoroutineOptions,
  cache: Map<string, DurablePromise>,
): Promise<number | string> {
  if (existing.state !== "pending") {
    return await decodePromiseValue(existing, opts) as number | string;
  }
  const value = freshRecordedValue(effect.kind, opts.network);
  try {
    const settled = await settleMarker(effect.id, value, opts, cache);
    // Another attempt may have settled this child first. The engine keeps the
    // first settlement, so return the retained value rather than the local one.
    if (settled !== undefined && settled.state !== "pending") {
      return await decodePromiseValue(settled, opts) as number | string;
    }
  } catch (err) {
    if (isProtectionError(err)) throw err;
    if (isUnrecognizedReply(err)) throw err;
    if (statusOf(err) !== undefined && !isInfrastructureError(err)) throw err;
    throw new VersionMarkerError(effect.id, err);
  }
  return value;
}

function freshRecordedValue(kind: RecordedEffect["kind"], network: Network): number | string {
  switch (kind) {
    case "now":
      return network.now?.() ?? Date.now();
    case "random":
      return Math.random();
    case "uuid":
      return randomUUID();
  }
}

async function decideVersion(
  effect: VersionEffect,
  journal: Journal,
  opts: CoroutineOptions,
  cache: Map<string, DurablePromise>,
): Promise<number> {
  let marker: DurablePromise | undefined;
  let version: number;
  try {
    marker = cache.get(effect.id) ?? (await fetchPromiseStrict(effect.id, opts.network));
    if (marker) cache.set(effect.id, marker);
    if (marker?.state === "resolved") {
      version = await decodePromiseValue(marker, opts) as number;
    } else {
      version = marker
        ? (await decodeStoredValueAsync(opts.codec, marker.param, marker.id, "param") as number)
        : effect.seq < journal.length
          ? 0
          : effect.latest;
      if (!opts.replay) {
        opts.codec.validateTags?.(effect.createReq.tags);
        const param = await encodeWithCodec(opts.codec, version, {
          promiseId: effect.id,
          field: "param",
        });
        await createMarker({ ...effect.createReq, param }, opts, cache);
        await settleMarker(effect.id, version, opts, cache);
      }
    }
  } catch (err) {
    if (err instanceof ValueDecodeError || isProtectionError(err)) throw err;
    if (isUnrecognizedReply(err)) throw err;
    if (statusOf(err) !== undefined && !isInfrastructureError(err)) throw err;
    throw new VersionMarkerError(effect.id, err);
  }
  opts.replay?.record({
    seq: effect.seq,
    childId: effect.id,
    kind: "version",
    fnName: effect.changeId,
    stored: marker ? await storedOutcome(marker, opts) : { state: "absent" },
  });
  return version;
}

// ---------------------------------------------------------------------------
// PendingHandle: sentinel fed to generator for pending local children.
// The Context.run implementation receives this and awaits the actual work.
// ---------------------------------------------------------------------------

export class PendingHandle {
  readonly kind = "pending-handle" as const;
  constructor(public readonly id: string) {}
}

// ---------------------------------------------------------------------------
// Execute a local child coroutine/function.
// ---------------------------------------------------------------------------

async function executeLocalChild(
  effect: RunEffect,
  timeoutAt: number,
  opts: CoroutineOptions,
  cache: Map<string, DurablePromise>,
): Promise<CoroutineResult> {
  const childId = effect.id;
  const registered = opts.registry.get(
    effect.fnName,
    effect.createReq.tags?.["workflow:fn-version"],
  );
  const fn = registered?.fn ?? effect.fn;
  const retryPolicy: RetryPolicy = registered?.retry ?? new Never();

  let childArgs = effect.args;
  if (opts.codec.protected === true) {
    if (effect.createReq.param === undefined) {
      throw new UnsupportedEnvelope({
        reason: "invalid_value",
        origin: opts.codec.origin,
        field: "param",
        promiseId: childId,
      });
    }
    const decoded = await decodeStoredValueAsync(
      opts.codec,
      effect.createReq.param,
      childId,
      "param",
    );
    childArgs = Array.isArray(decoded)
      ? decoded
      : decoded === undefined
        ? []
        : [decoded];
  }
  try {
    childArgs = validateWorkflowInput(effect.fnName, registered?.validate, childArgs);
  } catch (error) {
    if (!(error instanceof WorkflowInputValidationError)) throw error;
    const failure = await encodeFailureWithCodec(
      opts.codec,
      error,
      { promiseId: childId, field: "value", errorKind: "invalid_input" },
      () => invalidInputFailureValue(error),
    );
    await settleChildPromise(childId, "rejected", error, opts, cache, failure);
    return { type: "error", error };
  }

  let attempt = 0;
  while (true) {
    const delay = retryPolicy.nextDelayMs(attempt);
    if (delay === null) {
      const err = new Error(`Function "${effect.fnName}" exhausted retry attempts`);
      await settleChildPromise(childId, "rejected", err, opts, cache);
      return { type: "error", error: err };
    }
    if (delay > 0) {
      await sleep(delay);
    }

    try {
      const { Context } = await import("./context.js");
      const childCtx = new Context({
        corrId: childId,
        attempt,
        retryAttempt: attempt,
        network: opts.network,
        codec: opts.codec,
        pid: opts.pid,
        ttl: opts.ttl,
        group: opts.group,
        registry: opts.registry,
        parentTimeout: timeoutAt,
        cancellation: opts.cancellation,
      });
      let result: unknown;
      if (isGeneratorFunction(fn)) {
        // Run nested coroutine.
        const childGen = (fn as GeneratorFn)(childCtx, ...childArgs);
        const childResult = await runCoroutine(childId, childGen, { ...opts, preload: [] });
        if (childResult.type === "suspended") {
          // Propagate suspension: caller must also suspend.
          return childResult;
        }
        if (childResult.type === "error") {
          throw childResult.error;
        }
        result = childResult.value;
      } else {
        result = await Promise.resolve((fn as RegularFn)(childCtx, ...childArgs));
      }

      const settled = await settleChildPromise(
        childId,
        "resolved",
        result,
        opts,
        cache,
      );
      if (opts.codec.protected === true && settled !== undefined) {
        const decoded = await decodeStoredValueAsync(
          opts.codec,
          settled.value,
          settled.id,
          "value",
          { outcome: "resolved" },
        );
        return { type: "done", value: decoded };
      }
      return { type: "done", value: result };
    } catch (err) {
      if (isUnrecognizedReply(err)) throw err;
      if (isProtectionError(err)) throw err;
      if (
        isReleasable(err) ||
        err instanceof ValueDecodeError ||
        isInfrastructureError(err) ||
        statusOf(err) !== undefined
      ) {
        throw err;
      }
      attempt++;
      const nextDelay = retryPolicy.nextDelayMs(attempt);
      if (nextDelay === null) {
        await settleChildPromise(childId, "rejected", err, opts, cache);
        return { type: "error", error: err };
      }
      // Will retry on next loop iteration.
    }
  }
}

// ---------------------------------------------------------------------------
// Collect the outstanding children at a return or suspension boundary.
// ---------------------------------------------------------------------------

interface FlushResult {
  suspended: string[];
  failure: Extract<CoroutineResult, { type: "error" }> | undefined;
}

async function flushWork(
  pendingWork: Map<AwaitFutureEffect["future"], Promise<CoroutineResult>>,
): Promise<FlushResult> {
  const work = [...pendingWork.values()];
  pendingWork.clear();
  const settled = await Promise.allSettled(work);
  const suspended: string[] = [];
  let failure: FlushResult["failure"];
  for (const entry of settled) {
    if (entry.status === "rejected") throw entry.reason;
    const result = entry.value;
    if (result.type === "suspended") suspended.push(...result.awaiting);
    if (result.type === "error") failure ??= result;
  }
  return { suspended, failure };
}

// ---------------------------------------------------------------------------
// Server interaction helpers.
// ---------------------------------------------------------------------------

async function getExistingPromise(
  id: string,
  createReq: PromiseCreateData,
  opts: CoroutineOptions,
  cache: Map<string, DurablePromise>,
  onReplayStep?: () => void,
): Promise<DurablePromise | undefined> {
  const existing = cache.get(id) ?? (await fetchPromise(id, opts.network));
  if (!existing) return undefined;
  onReplayStep?.();
  cache.set(id, existing);
  assertSameCall(id, existing, createReq, opts.codec);
  return existing;
}

function assertSameCall(
  id: string,
  stored: DurablePromise,
  createReq: PromiseCreateData,
  codec?: Codec,
): void {
  codec?.validateTags?.(stored.tags);
  const expected = identityOf(stored.tags);
  const found = identityOf(createReq.tags);
  if (identitiesConflict(expected, found)) {
    throw new NondeterminismError(id, expected, found);
  }
  const storedDigest = stored.tags?.[ARGS_TAG];
  let foundDigest = createReq.tags?.[ARGS_TAG];
  if (
    codec !== undefined && isProtectedCodec(codec) &&
    storedDigest !== undefined &&
    foundDigest !== undefined &&
    storedDigest !== foundDigest
  ) {
    const args = (createReq as typeof createReq & {
      [MATERIALIZED_CODEC_VALUE]?: unknown;
    })[MATERIALIZED_CODEC_VALUE];
    if (args !== undefined) {
      const alias = codec.fingerprintAlias(storedDigest);
      foundDigest = codec.fingerprint(args, alias);
    }
  }
  if (storedDigest !== undefined && foundDigest !== undefined && storedDigest !== foundDigest) {
    throw new NondeterminismError(id, expected, found, { kind: "args", expected: storedDigest, found: foundDigest });
  }
}

async function getOrCreatePromise(
  id: string,
  createReq: PromiseCreateData,
  opts: CoroutineOptions,
  cache: Map<string, DurablePromise>,
  onReplayStep?: () => void,
): Promise<DurablePromise> {
  const existing = await getExistingPromise(id, createReq, opts, cache, onReplayStep);
  if (existing) return existing;

  const p = await sendPromiseCreate(createReq, opts);
  assertSameCall(id, p, createReq, opts.codec);
  cache.set(id, p);
  return p;
}

function parentCanceledFrom(
  error: unknown,
  createReq: PromiseCreateData,
  opts: CoroutineOptions,
): unknown {
  const mapped = mapCancellationError(error, "promise.create", {
    parentId: createReq.tags?.["workflow:parent"],
  });
  if (!(mapped instanceof ParentCanceledError)) return error;
  opts.onParentCanceled?.(mapped.parentId);
  return mapped;
}

async function sendPromiseCreate(
  createReq: PromiseCreateData,
  opts: CoroutineOptions,
): Promise<DurablePromise> {
  const createEnv: RequestEnvelope<PromiseCreateData> = {
    kind: "promise.create",
    head: { corrId: "", version: "" },
    data: createReq,
  };
  try {
    const resp = await opts.network.send<
      PromiseCreateData,
      { promise: DurablePromise }
    >(createEnv);
    return resp.data.promise;
  } catch (error) {
    throw parentCanceledFrom(error, createReq, opts);
  }
}

async function createTask(
  id: string,
  createReq: PromiseCreateData,
  opts: CoroutineOptions,
): Promise<void> {
  const rawTarget = createReq.tags?.["workflow:target"] ?? deliverySubject(opts.group, opts.network);
  // Normalize target to nats:// URL for NATS backends; LocalNetwork accepts plain subjects.
  const target = rawTarget.startsWith("nats://") ? rawTarget : `nats://${rawTarget}`;
  const actionData: PromiseCreateData = {
    ...createReq,
    tags: {
      ...(createReq.tags ?? {}),
      "workflow:target": target,
    },
  };
  // task.create action must be a full request envelope (server parses it as RawRequest).
  const taskData: TaskCreateData = {
    pid: opts.pid,
    ttl: opts.ttl,
    action: {
      kind: "promise.create",
      head: { corrId: "", version: VERSION },
      data: actionData,
    },
  };
  const env: RequestEnvelope<TaskCreateData> = {
    kind: "task.create",
    head: { corrId: "", version: "" },
    data: taskData,
  };
  try {
    await opts.network.send(env);
  } catch (err) {
    if (isUnrecognizedReply(err)) throw err;
    const parentCanceled = parentCanceledFrom(err, actionData, opts);
    if (parentCanceled instanceof ParentCanceledError) throw parentCanceled;
    if (isInfrastructureError(err)) throw new TaskCreateError(id, err);
    // Ignore conflicts (409): task may already exist.
    if (statusOf(err) !== 409) throw err;
  }
}

function isVersionedChild(createReq: PromiseCreateData): boolean {
  return createReq.tags?.["workflow:fn-version"] !== undefined;
}

async function settleChildPromise(
  id: string,
  state: "resolved" | "rejected",
  value: unknown,
  opts: CoroutineOptions,
  cache: Map<string, DurablePromise>,
  encodedOverride?: Value,
): Promise<DurablePromise | undefined> {
  const encoded: Value = encodedOverride ?? (state === "resolved"
    ? await encodeWithCodec(opts.codec, value, {
        promiseId: id,
        field: "value",
        outcome: "resolved",
      })
    : await encodeFailureWithCodec(
        opts.codec,
        value,
        { promiseId: id, field: "value", errorKind: "application" },
        () => opts.codec.encode(
          value instanceof Error ? { message: (value as Error).message } : value,
        ),
      ));

  const data: PromiseSettleData = {
    id,
    state,
    value: encoded,
  };
  const env: RequestEnvelope<PromiseSettleData> = {
    kind: "promise.settle",
    head: { corrId: "", version: "" },
    data,
  };
  try {
    const resp = await opts.network.send<PromiseSettleData, { promise: DurablePromise }>(env);
    const settled = resp.data?.promise;
    if (settled) {
      const previous = cache.get(id);
      const merged = { ...settled, tags: { ...previous?.tags, ...settled.tags } };
      cache.set(id, merged);
      return merged;
    }
    return undefined;
  } catch (err) {
    // A conflict can mean another attempt already settled this child.
    if (isLeaseConflict(err)) return cache.get(id);
    throw err;
  }
}

export async function sendTaskSuspend(
  taskId: string,
  version: number,
  awaiting: string[],
  network: Network,
): Promise<{ shouldResume: boolean; preload?: DurablePromise[] }> {
  return sendTaskSuspendObserved(taskId, version, awaiting, network, undefined);
}

export async function sendTaskSuspendObserved(
  taskId: string,
  version: number,
  awaiting: string[],
  network: Network,
  onCommitted: (() => void) | undefined,
): Promise<{ shouldResume: boolean; preload?: DurablePromise[] }> {
  // Each action must be a full request envelope matching the server's nested parse.
  const actions = awaiting.map((awaitedId) => ({
    kind: "promise.register_callback",
    head: { corrId: "", version: VERSION },
    data: { awaiter: taskId, awaited: awaitedId },
  }));

  const data: TaskSuspendData = {
    id: taskId,
    version,
    actions,
  };

  const env: RequestEnvelope<TaskSuspendData> = {
    kind: "task.suspend",
    head: { corrId: "", version: "" },
    data,
  };

  try {
    const resp = await network.send<TaskSuspendData, { preload?: DurablePromise[] }>(env);
    // Server returns 300 if the task should resume immediately.
    const shouldResume = resp.head.status === 300;
    const preload = resp.data?.preload;
    if (!shouldResume) onCommitted?.();
    return preload === undefined ? { shouldResume } : { shouldResume, preload };
  } catch (err) {
    if (isUnrecognizedReply(err)) throw err;
    if (isInfrastructureError(err)) throw new InfrastructureError(taskId, err);
    const status = statusOf(err);
    if (isLeaseConflict(err)) throw new LeaseLostError(taskId, version, err);
    if (status === 404) return { shouldResume: false };
    throw err;
  }
}

// ---------------------------------------------------------------------------
// Utility.
// ---------------------------------------------------------------------------

type GeneratorFn = (ctx: unknown, ...args: unknown[]) => Generator<Effect, unknown, unknown>;
type RegularFn = (ctx: unknown, ...args: unknown[]) => unknown;

function isGeneratorFunction(fn: unknown): boolean {
  if (typeof fn !== "function") return false;
  const ctor = fn.constructor;
  if (!ctor) return false;
  const name = ctor.name ?? "";
  return name === "GeneratorFunction" || name === "AsyncGeneratorFunction";
}

async function decodePromiseValue(
  p: DurablePromise,
  opts: CoroutineOptions,
): Promise<unknown> {
  if (opts.preloaded?.has(p.id)) return opts.preloaded.get(p.id);
  if (isEmptyValue(p.value)) {
    if (opts.codec.protected !== true) {
      if (p.state === "resolved") return undefined;
    } else if (
      isLifecycleSettlement(p.state, p.value) ||
      protocolAllowsEmptyValue(p.state, p.tags)
    ) {
      return undefined;
    }
  }
  opts.codec.validateTags?.(p.tags);
  return decodeStoredValueAsync(opts.codec, p.value, p.id, "value", {
    outcome: p.state === "resolved" ? "resolved" : "rejected",
  });
}

async function decodeOutcome(
  p: DurablePromise,
  opts: CoroutineOptions,
): Promise<unknown> {
  if (
    opts.codec.protected !== true &&
    p.state !== "resolved" &&
    isInterruptedValue(p.value)
  ) {
    return new InterruptedError(p.id);
  }
  if (isLifecycleSettlement(p.state, p.value)) {
    return new Error("child promise rejected: None");
  }
  const decoded = await decodePromiseValue(p, opts);
  if (p.state === "resolved") return decoded;
  if (opts.codec.protected === true) {
    const errorKind = p.value.headers?.[ERROR_HEADER];
    if (errorKind === "interrupted") return new InterruptedError(p.id);
    const payloadError = payloadTooLargeFromProtectedFailure(decoded, errorKind);
    if (payloadError !== undefined) return payloadError;
    if (isProtectedFailure(decoded)) return new ProtectedFailureError(decoded, errorKind);
    return new Error(`child promise settled with state ${p.state}`);
  }
  if (isInterruptedValue(p.value)) {
    return new InterruptedError(p.id);
  }
  if (p.state === "rejected") {
    const payloadError = payloadTooLargeFromValue(p.value);
    if (payloadError !== undefined) return payloadError;
  }
  return decoded;
}

async function storedOutcome(
  p: DurablePromise,
  opts: CoroutineOptions,
): Promise<StoredOutcome> {
  if (p.state === "pending") return { state: "pending" };
  if (p.state === "resolved") {
    return { state: "resolved", value: await decodePromiseValue(p, opts) };
  }
  return { state: "rejected", error: await decodeOutcome(p, opts) };
}

// ---------------------------------------------------------------------------
// Durable compensation execution.
// ---------------------------------------------------------------------------

interface CompensationLease {
  readonly pid: string;
  readonly version: number;
}

const compensationLeases = new WeakMap<Network, Map<string, CompensationLease>>();

function missingCompensationCapability(): EngineIncompatibleError {
  return new EngineIncompatibleError(
    `compensation requires engine capability ${COMPENSATION_CAPABILITY}`,
    { missingCapabilities: [COMPENSATION_CAPABILITY] },
  );
}

export async function requireCompensationCapability(
  opts: Pick<
    CoroutineOptions,
    "network" | "capabilities" | "discoverCapabilities" | "replay"
  >,
): Promise<void> {
  const local = (
    opts.network as {
      capabilities?: { compensation?: unknown };
    }
  ).capabilities;
  if (local && typeof local.compensation === "boolean") {
    if (local.compensation) return;
    throw missingCompensationCapability();
  }
  if (opts.capabilities?.has(COMPENSATION_CAPABILITY)) return;
  if (opts.capabilities === undefined && opts.discoverCapabilities !== undefined) {
    const discovered = await opts.discoverCapabilities();
    if (discovered?.has(COMPENSATION_CAPABILITY)) return;
  }
  throw missingCompensationCapability();
}

async function resolveCompensationLease(
  opts: CoroutineOptions,
  runId: string,
  registered: RegisteredFn | undefined,
): Promise<CompensationLease> {
  if (opts.taskVersion !== undefined) {
    return { pid: opts.pid, version: opts.taskVersion };
  }

  const local = (
    opts.network as {
      capabilities?: { compensation?: unknown };
    }
  ).capabilities;
  if (!local || local.compensation !== true) {
    throw new EngineIncompatibleError(
      "compensation requires a worker task lease",
      { missingCapabilities: [COMPENSATION_CAPABILITY] },
    );
  }

  let byRun = compensationLeases.get(opts.network);
  if (byRun === undefined) {
    byRun = new Map();
    compensationLeases.set(opts.network, byRun);
  }
  const cached = byRun.get(runId);
  if (cached !== undefined) return cached;

  let task: Task | undefined;
  try {
    const response = await opts.network.send<{ id: string }, { task: Task }>({
      kind: "task.get",
      head: { corrId: "", version: "" },
      data: { id: runId },
    });
    task = response.data.task;
  } catch (error) {
    if (!isNotFound(error)) throw error;
  }

  if (task?.state === "acquired" && task.pid === opts.pid) {
    const lease = { pid: opts.pid, version: task.version };
    byRun.set(runId, lease);
    return lease;
  }

  const response = await opts.network.send<TaskAcquireData, TaskCreateResponse>({
    kind: "task.acquire",
    head: { corrId: "", version: "" },
    data: {
      id: runId,
      version: task?.version ?? 0,
      pid: opts.pid,
      ttl: opts.ttl,
      ...(registered?.version !== undefined
        ? { declaration: [{ function: registered.name, version: registered.version }] }
        : {}),
    },
  });
  const lease = { pid: opts.pid, version: response.data.task.version };
  byRun.set(runId, lease);
  return lease;
}

function isOpaqueValue(value: unknown): value is Value {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return false;
  }
  if (value instanceof Error) return false;
  const record = value as Record<string, unknown>;
  for (const [key, entry] of Object.entries(record)) {
    if (key === "data") {
      if (entry !== undefined && typeof entry !== "string") return false;
      continue;
    }
    if (key === "headers") {
      if (entry === undefined) continue;
      if (typeof entry !== "object" || entry === null || Array.isArray(entry)) {
        return false;
      }
      for (const header of Object.values(entry)) {
        if (typeof header !== "string") return false;
      }
      continue;
    }
    return false;
  }
  return true;
}

async function resolveOriginalFailureForAttempt(
  effect: CompensationEffect,
  opts: CoroutineOptions,
  namespace: CompensationNamespace,
): Promise<CompensationFailureInput> {
  if (!isProtectedCodec(opts.codec)) {
    return resolveOriginalFailure(effect, opts);
  }

  // A protected Value is sealed with a fresh nonce, so re-sealing an existing
  // run's failure changes the compensation intent. Read the stored Value on
  // every protected attempt: a worker can re-enter this effect within one
  // acquired lease after a should-resume response, so the task version is not
  // a reliable first-attempt signal. begin authenticates the stored Value
  // under the run id before it sends it.
  let current: CompensationReadResult;
  try {
    current = await namespace.get(effect.runId);
  } catch (error) {
    if (!isNotFound(error)) throw error;
    return resolveOriginalFailure(effect, opts);
  }
  const stored = current.record.originalFailure;
  return {
    ...(stored.childId !== undefined ? { childId: stored.childId } : {}),
    value: stored.value,
  };
}

export async function resolveOriginalFailure(
  effect: CompensationEffect,
  opts: CoroutineOptions,
): Promise<CompensationFailureInput> {
  if (effect.options.originalFailure !== undefined) {
    return effect.options.originalFailure;
  }
  const childId = effect.options.failureChildId;
  if (childId !== undefined) {
    const child = await fetchPromise(childId, opts.network);
    if (child !== undefined) {
      if (isProtectedCodec(opts.codec)) {
        if (
          child.state.startsWith("rejected") &&
          !isLifecycleSettlement(child.state, child.value)
        ) {
          const decoded = await opts.codec.decodeAsync(child.value, {
            promiseId: childId,
            field: "value",
            outcome: "rejected",
          });
          const errorKind = (child.value.headers?.[ERROR_HEADER] ??
            "application") as ErrorKind;
          return {
            childId,
            value: await opts.codec.encodeFailure(decoded, {
              promiseId: effect.runId,
              field: "value",
              errorKind,
            }),
          };
        }
      } else {
        return { childId, value: child.value };
      }
    }
  }
  const failure = effect.options.failure;
  if (opts.codec.protected === true && isOpaqueValue(failure)) {
    throw new UnsupportedEnvelope({
      reason: "invalid_value",
      origin: opts.codec.origin,
      field: "value",
      promiseId: effect.runId,
    });
  }
  const value = isOpaqueValue(failure)
    ? failure
    : await encodeFailureWithCodec(
        opts.codec,
        failure,
        {
          promiseId: effect.runId,
          field: "value",
          errorKind: "application",
        },
        () => opts.codec.encode(
          failure instanceof Error ? { message: failure.message } : failure,
        ),
      );
  return {
    ...(childId !== undefined ? { childId } : {}),
    value,
  };
}

function compensationBatches(
  actions: readonly CompensationAction[],
): readonly (readonly CompensationAction[])[] {
  const sorted = [...actions].sort(
    (left, right) =>
      left.order - right.order ||
      left.declarationIndex - right.declarationIndex,
  );
  const batches: CompensationAction[][] = [];
  const consumed = new Set<string>();
  for (const action of sorted) {
    if (consumed.has(action.actionId)) continue;
    if (action.group !== undefined) {
      const group = sorted.filter(
        (candidate) => candidate.group === action.group,
      );
      for (const member of group) consumed.add(member.actionId);
      batches.push(group);
      continue;
    }
    consumed.add(action.actionId);
    batches.push([action]);
  }
  return batches;
}

function actionCanExecute(action: CompensationAction): boolean {
  if (action.outcome !== undefined) return false;
  return action.state === "not_started" || action.state === "in_progress";
}

function evidenceFor(
  definition: CompensationActionDefinition,
  outcome: CompensationActionOutcome,
  value: unknown,
  error: unknown,
): string | undefined {
  if (typeof definition.evidence === "function") {
    const observed = definition.evidence({ outcome, value, error });
    if (observed !== undefined) return observed;
  } else if (definition.evidence !== undefined) {
    return definition.evidence;
  }
  if (outcome !== "completed" && error instanceof Error) {
    return error.message;
  }
  return undefined;
}

interface ActionExecutionOutcome {
  readonly type: "outcome";
  readonly actionId: string;
  readonly outcome: CompensationActionOutcome;
  readonly childId: string;
  readonly value: Value;
  readonly evidence?: string;
  readonly allowedResolutions?: readonly string[];
}

interface ActionExecutionSuspended {
  readonly type: "suspended";
  readonly actionId: string;
  readonly awaiting: string[];
}

type ActionExecution = ActionExecutionOutcome | ActionExecutionSuspended;

async function settledActionOutcome(
  child: DurablePromise,
  action: CompensationAction,
  definition: CompensationActionDefinition,
  opts: CoroutineOptions,
): Promise<ActionExecutionOutcome> {
  let unknown = false;
  let markerEvidence: string | undefined;
  if (child.state !== "resolved") {
    if (opts.codec.protected === true) {
      if (
        !isEmptyValue(child.value) &&
        !isLifecycleSettlement(child.state, child.value)
      ) {
        opts.codec.validateTags?.(child.tags);
        const decoded = await decodeStoredValueAsync(
          opts.codec,
          child.value,
          child.id,
          "value",
          { outcome: "rejected" },
        );
        const marker = compensationUnknownFromFailure(decoded);
        unknown = marker.unknown;
        markerEvidence = marker.evidence;
      }
    } else {
      unknown = isCompensationUnknownValue(child.value);
      markerEvidence = compensationUnknownEvidence(child.value);
    }
  }
  const outcome: CompensationActionOutcome =
    child.state === "resolved" ? "completed" : unknown ? "unknown" : "failed";
  const evidence = outcome === "unknown"
    ? markerEvidence
    : evidenceFor(definition, outcome, undefined, undefined);
  return {
    type: "outcome",
    actionId: action.actionId,
    outcome,
    childId: child.id,
    value: child.value,
    ...(evidence !== undefined ? { evidence } : {}),
    ...(definition.allowedResolutions !== undefined
      ? { allowedResolutions: definition.allowedResolutions }
      : {}),
  };
}

async function settleCompensationChild(
  childId: string,
  state: "resolved" | "rejected",
  value: Value,
  opts: CoroutineOptions,
): Promise<DurablePromise> {
  const response = await opts.network.send<
    PromiseSettleData,
    { promise: DurablePromise }
  >({
    kind: "promise.settle",
    head: { corrId: "", version: "" },
    data: { id: childId, state, value },
  });
  return response.data.promise;
}

async function executeCompensationAction(
  action: CompensationAction,
  definition: CompensationActionDefinition,
  effect: CompensationEffect,
  opts: CoroutineOptions,
): Promise<ActionExecution> {
  const fnName =
    definition.fnName ?? (definition.run.name || definition.actionKey);
  const args = [...(definition.args ?? [])];
  const param = await encodeWithCodec(opts.codec, args, {
    promiseId: action.compensationChildId,
    field: "param",
  });
  const createReq: PromiseCreateData = {
    id: action.compensationChildId,
    timeoutAt: effect.parentTimeout,
    param,
    tags: {
      "workflow:scope": "local",
      "workflow:branch": effect.runId,
      "workflow:parent": effect.runId,
      "workflow:fn": fnName,
      "workflow:invoke": fnName,
      "workflow:compensation": "true",
      "workflow:compensation-action": action.actionId,
      ...(opts.codec.protected === true
        ? { [ARGS_TAG]: opts.codec.fingerprint!(args) }
        : digestArgs(args) !== undefined
          ? { [ARGS_TAG]: digestArgs(args)! }
          : {}),
    },
  };
  await materializeCreateParam(createReq, opts.codec);

  let child = await fetchPromise(action.compensationChildId, opts.network);
  const existed = child !== undefined;
  if (child !== undefined) {
    assertSameCall(child.id, child, createReq, opts.codec);
  } else {
    child = await sendPromiseCreate(createReq, opts);
  }
  if (child.state !== "pending") {
    return await settledActionOutcome(child, action, definition, opts);
  }

  const registered = opts.registry.get(fnName);
  const idempotent = definition.idempotent ?? registered?.idempotent ?? true;
  if (existed && !idempotent) {
    const interrupted = await encodeFailureWithCodec(
      opts.codec,
      new InterruptedError(child.id),
      { promiseId: child.id, field: "value", errorKind: "interrupted" },
      () => interruptedValue(),
    );
    const settled = await settleCompensationChild(
      child.id,
      "rejected",
      interrupted,
      opts,
    );
    return await settledActionOutcome(settled, action, definition, opts);
  }

  const retry = definition.retry ?? registered?.retry ?? new Never();
  const fn = (registered?.fn ?? definition.run) as (
    ...args: unknown[]
  ) => unknown;
  let invocationArgs = args;
  if (opts.codec.protected === true) {
    const decoded = await decodeStoredValueAsync(
      opts.codec,
      child.param,
      child.id,
      "param",
    );
    invocationArgs = Array.isArray(decoded)
      ? decoded
      : decoded === undefined
        ? []
        : [decoded];
  }

  let attempt = 0;
  while (true) {
    const delay = retry.nextDelayMs(attempt);
    if (delay === null) {
      const error = new Error(
        `compensation action "${definition.actionKey}" exhausted retry attempts`,
      );
      const failureValue = await encodeFailureWithCodec(
        opts.codec,
        error,
        { promiseId: child.id, field: "value", errorKind: "application" },
        () => opts.codec.encode({ message: error.message }),
      );
      const settled = await settleCompensationChild(
        child.id,
        "rejected",
        failureValue,
        opts,
      );
      return await settledActionOutcome(settled, action, definition, opts);
    }
    if (delay > 0) await sleep(delay);

    let inputArgs = invocationArgs;
    try {
      inputArgs = validateWorkflowInput(fnName, registered?.validate, invocationArgs);
    } catch (error) {
      if (!(error instanceof WorkflowInputValidationError)) throw error;
      const failureValue = await encodeFailureWithCodec(
        opts.codec,
        error,
        { promiseId: child.id, field: "value", errorKind: "invalid_input" },
        () => invalidInputFailureValue(error),
      );
      const settled = await settleCompensationChild(
        child.id,
        "rejected",
        failureValue,
        opts,
      );
      return await settledActionOutcome(settled, action, definition, opts);
    }

    try {
      const { Context } = await import("./context.js");
      const childCtx = new Context({
        corrId: child.id,
        attempt,
        retryAttempt: attempt,
        network: opts.network,
        codec: opts.codec,
        pid: opts.pid,
        ttl: opts.ttl,
        group: opts.group,
        registry: opts.registry,
        parentTimeout: effect.parentTimeout,
        cancellation: opts.cancellation,
      });

      let value: unknown;
      if (isGeneratorFunction(fn)) {
        const childOptions: CoroutineOptions = {
          ...opts,
          preload: [],
        };
        delete childOptions.preloaded;
        delete childOptions.taskId;
        delete childOptions.taskVersion;
        delete childOptions.observeReplay;
        const childResult = await runCoroutine(
          child.id,
          (fn as GeneratorFn)(childCtx, ...inputArgs),
          childOptions,
        );
        if (childResult.type === "suspended") {
          return {
            type: "suspended",
            actionId: action.actionId,
            awaiting: childResult.awaiting,
          };
        }
        if (childResult.type === "error") {
          throw childResult.error;
        }
        value = childResult.value;
      } else {
        value = await Promise.resolve(fn(childCtx, ...inputArgs));
      }

      const encodedValue = await encodeWithCodec(opts.codec, value, {
        promiseId: child.id,
        field: "value",
        outcome: "resolved",
      });
      const settled = await settleCompensationChild(
        child.id,
        "resolved",
        encodedValue,
        opts,
      );
      return await settledActionOutcome(settled, action, definition, opts);
    } catch (error) {
      if (error instanceof CompensationActionUnknownError) {
        const evidence = error.evidence ??
          (typeof definition.evidence === "string"
            ? definition.evidence
            : undefined);
        const failureValue = isProtectedCodec(opts.codec)
          ? await opts.codec.encodeFailure(
              compensationUnknownFailure(error.message, evidence),
              {
                promiseId: child.id,
                field: "value",
                errorKind: "application",
              },
            )
          : compensationUnknownValue(evidence);
        const settled = await settleCompensationChild(
          child.id,
          "rejected",
          failureValue,
          opts,
        );
        return await settledActionOutcome(settled, action, definition, opts);
      }
      if (
        isUnrecognizedReply(error) ||
        isReleasable(error) ||
        error instanceof ValueDecodeError ||
        isInfrastructureError(error) ||
        statusOf(error) !== undefined
      ) {
        throw error;
      }
      const nextAttempt = attempt + 1;
      if (retry.nextDelayMs(nextAttempt) === null) {
        const failureValue = await encodeFailureWithCodec(
          opts.codec,
          error,
          { promiseId: child.id, field: "value", errorKind: "application" },
          () => opts.codec.encode(
            error instanceof Error ? { message: error.message } : error,
          ),
        );
        const settled = await settleCompensationChild(
          child.id,
          "rejected",
          failureValue,
          opts,
        );
        return await settledActionOutcome(settled, action, definition, opts);
      }
      attempt = nextAttempt;
    }
  }
}

function actionReportData(
  outcome: ActionExecutionOutcome,
): {
  outcome: CompensationActionOutcome;
  evidence?: string;
  failure?: CompensationFailureInput;
  allowedResolutions?: readonly string[];
} {
  const evidence = outcome.evidence;
  return {
    outcome: outcome.outcome,
    ...(evidence !== undefined ? { evidence } : {}),
    ...(outcome.outcome !== "completed"
      ? {
          failure: {
            childId: outcome.childId,
            value: outcome.value,
          },
        }
      : {}),
    ...(outcome.allowedResolutions !== undefined
      ? { allowedResolutions: outcome.allowedResolutions }
      : {}),
  };
}

type CompensationExecution =
  | { readonly type: "done"; readonly result: CompensationRunResult }
  | { readonly type: "suspended"; readonly awaiting: string[] };

async function executeCompensationEffect(
  effect: CompensationEffect,
  opts: CoroutineOptions,
  registered: RegisteredFn | undefined,
): Promise<CompensationExecution> {
  await requireCompensationCapability(opts);
  const namespace = new CompensationNamespace(opts.network, opts.codec);

  if (opts.replay) {
    try {
      return {
        type: "done",
        result: compensationRunResult(await namespace.get(effect.runId)),
      };
    } catch (error) {
      if (isNotFound(error)) {
        throw new ReplayHalt({
          type: "new-effect",
          childId: `${effect.runId}/compensation`,
        });
      }
      throw error;
    }
  }

  const lease = await resolveCompensationLease(opts, effect.runId, registered);
  const originalFailure = await resolveOriginalFailureForAttempt(
    effect,
    opts,
    namespace,
  );
  const begun = await namespace.begin(effect.runId, {
    pid: lease.pid,
    version: lease.version,
    originalFailure,
    actions: effect.actions.map((action) => ({
      actionId: action.actionId,
      targetChildId: action.targetChildId,
      ...(action.order !== undefined ? { order: action.order } : {}),
      ...(action.group !== undefined ? { group: action.group } : {}),
    })),
  });
  let record = begun.compensation;
  let promise = begun.promise;
  const definitions = new Map(
    effect.actions.map((action) => [action.actionId, action]),
  );

  if (record.outcome !== undefined || record.phase === "interrupted") {
    return { type: "done", result: compensationRunResult({ record, promise, compensation: record }) };
  }

  for (const batch of compensationBatches(record.actions)) {
    if (record.outcome !== undefined) break;
    if (record.intervention?.status === "open") break;

    const executable = batch.filter(actionCanExecute);
    if (executable.length === 0) continue;

    for (const action of executable) {
      if (action.state !== "not_started") continue;
      const started = await namespace.reportAction(effect.runId, {
        pid: lease.pid,
        version: lease.version,
        actionId: action.actionId,
      });
      record = started.compensation;
      promise = started.promise;
    }

    const executions = await Promise.all(
      executable.map(async (action): Promise<ActionExecution> => {
        const definition = definitions.get(action.actionId);
        if (definition === undefined) {
          throw new Error(
            `compensation plan has no action for ${action.actionId}`,
          );
        }
        return executeCompensationAction(action, definition, effect, opts);
      }),
    );

    const suspended = executions.filter(
      (execution): execution is ActionExecutionSuspended =>
        execution.type === "suspended",
    );
    const outcomes = executions.filter(
      (execution): execution is ActionExecutionOutcome =>
        execution.type === "outcome",
    );
    for (const suspension of suspended) {
      const waitId = suspension.awaiting[0];
      const waiting = await namespace.reportAction(effect.runId, {
        pid: lease.pid,
        version: lease.version,
        actionId: suspension.actionId,
        ...(waitId !== undefined ? { externalWaitId: waitId } : {}),
        waitReason: "compensation action suspended",
      });
      record = waiting.compensation;
      promise = waiting.promise;
    }
    const ordered = [
      ...outcomes.filter((outcome) => outcome.outcome === "completed"),
      ...outcomes.filter((outcome) => outcome.outcome === "unknown"),
      ...outcomes.filter((outcome) => outcome.outcome === "failed"),
    ];
    for (const outcome of ordered) {
      const report = actionReportData(outcome);
      const reported = await namespace.reportAction(effect.runId, {
        pid: lease.pid,
        version: lease.version,
        actionId: outcome.actionId,
        ...report,
      });
      record = reported.compensation;
      promise = reported.promise;
    }

    if (record.outcome !== undefined || record.phase === "interrupted") break;
    if (record.intervention?.status === "open") break;
    if (suspended.length > 0) {
      return {
        type: "suspended",
        awaiting: [...new Set(suspended.flatMap((entry) => entry.awaiting))],
      };
    }
  }

  return {
    type: "done",
    result: compensationRunResult({ record, promise, compensation: record }),
  };
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}
