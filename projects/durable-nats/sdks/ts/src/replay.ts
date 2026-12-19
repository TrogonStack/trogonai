/**
 * Replay debugger: re-runs a stored execution with the code currently
 * registered, without writing anything (see docs/replay-semantics.md).
 */

import type { Network } from "./network.js";
import {
  ProtectedCodec,
  defaultCodec,
  isProtectedCodec,
  type Codec,
} from "./codec.js";
import { Context } from "./context.js";
import {
  NondeterminismError,
  ValueDecodeError,
  ProtectedFailureError,
  decodeStoredValueAsync,
  isProtectionError,
  isProtectedFailure,
} from "./errors.js";
import type { FunctionRegistry } from "./registry.js";
import { noOpTrace, type TraceCollector } from "./trace.js";
import type { DurablePromise, RequestEnvelope, ResponseEnvelope, Value } from "./wire.js";
import { ReplayHalt, runCoroutine, type Effect } from "./coroutine.js";
import {
  PayloadProtection,
  canonicalEncode,
  isLifecycleSettlement,
  type PayloadProtectionOptions,
} from "./protection.js";
import { base64UrlEncode } from "./protection.js";

export type ReplayCallKind =
  | "step"
  | "rpc"
  | "detached"
  | "sleep"
  | "external"
  | "race"
  | "version"
  | "now"
  | "random"
  | "uuid"
  | "signal-bind"
  | "signal-receive";

export type StoredOutcome =
  | { state: "absent" }
  | { state: "pending" }
  | { state: "resolved"; value: unknown }
  | { state: "rejected"; error: unknown };

/** One call the replayed code made, with what the journal holds for it. */
export interface ReplayCall {
  /** Sequence number of the call; for a version call, the position it was made at. Null for effects built outside Context. */
  seq: number | null;
  childId: string;
  kind: ReplayCallKind;
  /** Function name, the change ID for a version call, or the reserved name for a recorded value. */
  fnName: string | undefined;
  stored: StoredOutcome;
}

export type ReplayOutcome =
  | { type: "completed"; value: unknown; matchesStored: boolean | undefined }
  | { type: "failed"; error: unknown; matchesStored: boolean | undefined }
  | { type: "corrupt"; error: unknown }
  | { type: "diverged"; error: NondeterminismError }
  | { type: "new-effect"; childId: string }
  | { type: "frontier"; childId: string };

export interface ReplayReport {
  rootId: string;
  fnName: string;
  calls: ReplayCall[];
  outcome: ReplayOutcome;
  /** Number of network requests the replay attempted, including rejected writes. */
  providerCalls: number;
}

export interface ReplayOptions {
  network: Network;
  /** Registry that may hold patched code. */
  registry: FunctionRegistry;
  rootId: string;
  codec?: Codec;
  /** Protected-origin configuration. Overrides a custom clear codec. */
  payloadProtection?: PayloadProtection | PayloadProtectionOptions;
  /** Protected origin name. Required when payloadProtection is supplied. */
  origin?: string;
  trace?: TraceCollector;
}

/** Reads only: any request other than promise.get is a bug in replay. */
export class ReadOnlyNetwork implements Network {
  constructor(private readonly inner: Network) {}

  async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    if (env.kind !== "promise.get") {
      throw new Error(`replay attempted a write: ${env.kind}`);
    }
    return this.inner.send<D, R>(env);
  }

  subscribe(): Promise<() => void> {
    return Promise.reject(new Error("replay does not subscribe"));
  }

  publish(): Promise<void> {
    return Promise.reject(new Error("replay attempted a write: publish"));
  }

  close(): Promise<void> {
    return Promise.resolve();
  }
}

function countProviderCalls(network: Network, onCall: () => void): Network {
  return {
    send: (env, options) => {
      onCall();
      return network.send(env, options);
    },
    subscribe: (subject, cb) => {
      onCall();
      return network.subscribe(subject, cb);
    },
    publish: (subject, data) => {
      onCall();
      return network.publish(subject, data);
    },
    close: () => network.close(),
    ...(network.now ? { now: () => network.now!() } : {}),
    ...(network.onStatus ? { onStatus: (listener) => network.onStatus!(listener) } : {}),
  };
}

export async function replay(opts: ReplayOptions): Promise<ReplayReport> {
  const protection = opts.payloadProtection === undefined
    ? undefined
    : opts.payloadProtection instanceof PayloadProtection
      ? opts.payloadProtection
      : new PayloadProtection(opts.payloadProtection);
  const origin = opts.origin ?? opts.codec?.origin ?? "replay";
  const codec = protection !== undefined
    ? new ProtectedCodec(origin, protection)
    : opts.codec ?? defaultCodec;
  let providerCalls = 0;
  const network = countProviderCalls(new ReadOnlyNetwork(opts.network), () => {
    providerCalls++;
  });

  const getEnv: RequestEnvelope<{ id: string }> = {
    kind: "promise.get",
    head: { corrId: "", version: "" },
    data: { id: opts.rootId },
  };
  const root = (await network.send<{ id: string }, { promise: DurablePromise }>(getEnv)).data.promise;

  const fnName = root.tags["workflow:fn"] ?? root.tags["workflow:invoke"] ?? root.tags["workflow:target"];
  const fnVersion = root.tags["workflow:fn-version"];
  const registered = fnName ? opts.registry.get(fnName, fnVersion) : undefined;
  if (!fnName || !registered) {
    throw new Error(`replay: no function registered for root ${opts.rootId} ("${fnName ?? ""}")`);
  }
  if (!isGeneratorFunction(registered.fn)) {
    throw new Error(`replay: "${fnName}" is not a generator function, so it has no journal to replay`);
  }

  const calls: ReplayCall[] = [];
  let decoded: unknown;
  try {
    codec.validateTags?.(root.tags);
    decoded = await decodeStoredValueAsync(codec, root.param, root.id, "param");
  } catch (err) {
    if (
      isProtectedCodec(codec) &&
      (err instanceof ValueDecodeError || isProtectionError(err))
    ) {
      return redactedReplayReport({
        rootId: opts.rootId,
        fnName,
        calls,
        outcome: { type: "corrupt", error: err },
        providerCalls,
      });
    }
    throw err;
  }
  const args = Array.isArray(decoded) ? decoded : decoded === undefined ? [] : [decoded];

  const ctx = new Context({
    corrId: opts.rootId,
    attempt: 0,
    network,
    codec,
    pid: "replay",
    ttl: 0,
    group: "replay",
    registry: opts.registry,
    parentTimeout: root.timeoutAt,
    callVersion: fnVersion,
  });
  const gen = (registered.fn as (ctx: Context, ...args: unknown[]) => Generator<Effect, unknown, unknown>)(
    ctx,
    ...args,
  );

  const outcome = await run();
  const report: ReplayReport = {
    rootId: opts.rootId,
    fnName,
    calls,
    outcome,
    providerCalls,
  };
  return isProtectedCodec(codec) ? redactedReplayReport(report) : report;

  async function run(): Promise<ReplayOutcome> {
    try {
      const result = await runCoroutine(opts.rootId, gen, {
        network,
        codec,
        pid: "replay",
        ttl: 0,
        group: "replay",
        registry: opts.registry,
        trace: opts.trace ?? noOpTrace,
        replay: { record: (call) => calls.push(call) },
      });
      switch (result.type) {
        case "done":
          return {
            type: "completed",
            value: result.value,
            matchesStored: await matchesStoredValue(result.value),
          };
        case "error":
          return {
            type: "failed",
            error: result.error,
            matchesStored: await matchesStoredError(result.error),
          };
        case "suspended":
          throw new Error("replay: engine suspended in read-only mode");
      }
    } catch (err) {
      if (err instanceof NondeterminismError) return { type: "diverged", error: err };
      if (err instanceof ReplayHalt) return err.reason;
      if (
        isProtectedCodec(codec) &&
        (err instanceof ValueDecodeError || isProtectionError(err))
      ) {
        return { type: "corrupt", error: err };
      }
      throw err;
    }
  }

  async function matchesStoredValue(value: unknown): Promise<boolean | undefined> {
    if (root.state === "pending") return undefined;
    if (isLifecycleSettlement(root.state, root.value)) return undefined;
    if (!isProtectedCodec(codec)) {
      if (root.state !== "resolved") return undefined;
      const stored = await decodeStoredValueAsync(codec, root.value, root.id, "value", {
        outcome: "resolved",
      });
      return valuesEqual(value, stored);
    }
    const stored = await decodeStoredValueAsync(codec, root.value, root.id, "value", {
      outcome: root.state === "resolved" ? "resolved" : "rejected",
    });
    return root.state === "resolved" ? valuesEqual(value, stored) : undefined;
  }

  async function matchesStoredError(error: unknown): Promise<boolean | undefined> {
    if (root.state === "pending") return undefined;
    if (isLifecycleSettlement(root.state, root.value)) return undefined;
    if (isProtectedCodec(codec)) {
      if (root.state === "resolved") {
        await decodeStoredValueAsync(codec, root.value, root.id, "value", {
          outcome: "resolved",
        });
        return undefined;
      }
      const stored = await decodeStoredValueAsync(codec, root.value, root.id, "value", {
        outcome: "rejected",
      });
      const found = error instanceof ProtectedFailureError
        ? error.reason
        : error instanceof Error
          ? codec.failureObject(error)
          : error;
      return valuesEqual(found, stored);
    }
    if (root.state === "resolved") return undefined;
    const stored = await storedRejection(codec, root.value, root.id);
    const found = error instanceof Error ? { message: error.message } : error;
    return valuesEqual(found, stored);
  }

  function valuesEqual(left: unknown, right: unknown): boolean {
    if (isProtectedCodec(codec)) {
      try {
        return base64UrlEncode(canonicalEncode(left)) === base64UrlEncode(canonicalEncode(right));
      } catch {
        return false;
      }
    }
    return deepEqual(normalize(left), normalize(right));
  }
}

async function storedRejection(
  codec: Codec,
  value: Value,
  promiseId: string,
): Promise<unknown> {
  if (value.data) {
    return decodeStoredValueAsync(codec, value, promiseId, "value", {
      outcome: "rejected",
    });
  }
  const header = value.headers?.["error"];
  if (header === undefined) return undefined;
  try {
    return JSON.parse(header) as unknown;
  } catch {
    return header;
  }
}

function normalize(value: unknown): unknown {
  return value === undefined ? null : JSON.parse(JSON.stringify(value));
}

function deepEqual(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (typeof a !== "object" || typeof b !== "object" || a === null || b === null) return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  const ka = Object.keys(a);
  const kb = Object.keys(b);
  if (ka.length !== kb.length) return false;
  return ka.every((k) => deepEqual((a as Record<string, unknown>)[k], (b as Record<string, unknown>)[k]));
}

const REDACTED_REPLAY_VALUE = { redacted: true, reason: "protected" } as const;

function redactedStoredOutcome(outcome: StoredOutcome): StoredOutcome {
  switch (outcome.state) {
    case "resolved":
      return { state: "resolved", value: REDACTED_REPLAY_VALUE };
    case "rejected":
      return { state: "rejected", error: REDACTED_REPLAY_VALUE };
    default:
      return outcome;
  }
}

function redactedReplayOutcome(outcome: ReplayOutcome): ReplayOutcome {
  switch (outcome.type) {
    case "completed":
      return {
        type: "completed",
        value: REDACTED_REPLAY_VALUE,
        matchesStored: outcome.matchesStored,
      };
    case "failed":
      return {
        type: "failed",
        error: REDACTED_REPLAY_VALUE,
        matchesStored: outcome.matchesStored,
      };
    case "corrupt":
      return { type: "corrupt", error: redactedCorrupt(outcome.error) };
    default:
      return outcome;
  }
}

function redactedCorrupt(error: unknown): Record<string, unknown> {
  if (isProtectionError(error)) {
    return { type: error.name, reason: error.reason };
  }
  if (error instanceof ValueDecodeError) {
    return { type: error.name, reason: "decode_failed" };
  }
  const type = error instanceof Error ? error.name : "Error";
  return { type, reason: "corrupt" };
}

/** Keeps typed values in memory while redacting string and JSON output. */
export function redactedReplayReport(report: ReplayReport): ReplayReport {
  const redacted = {
    rootId: report.rootId,
    fnName: report.fnName,
    calls: report.calls.map((call) => ({
      ...call,
      stored: redactedStoredOutcome(call.stored),
    })),
    outcome: redactedReplayOutcome(report.outcome),
    providerCalls: report.providerCalls,
  };
  Object.defineProperties(report, {
    toJSON: { value: () => redacted, enumerable: false, configurable: true },
    toString: {
      value: () => JSON.stringify(redacted),
      enumerable: false,
      configurable: true,
    },
  });
  return report;
}

function isGeneratorFunction(fn: unknown): boolean {
  if (typeof fn !== "function") return false;
  const name = (fn.constructor as { name?: string } | undefined)?.name ?? "";
  return name === "GeneratorFunction" || name === "AsyncGeneratorFunction";
}
