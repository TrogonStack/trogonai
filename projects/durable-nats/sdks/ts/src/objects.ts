import { createHash } from "node:crypto";
import { isDeepStrictEqual, types } from "node:util";
import { defaultCodec, isProtectedCodec, JsonBase64Codec, type Codec } from "./codec.js";
import { statusOf } from "./errors.js";
import { ObjectTurn, ObjectTurnBusyError, ObjectTurnLostError, type ObjectTurnOptions } from "./objectTurn.js";
import type { Network } from "./network.js";
import { canonicalDecode, canonicalEncode } from "./protection.js";
import { isRecord } from "./reply.js";
import type {
  ObjectCommitData,
  ObjectCommitResponseData,
  ObjectGetData,
  ObjectGetResponseData,
  ObjectReceipt,
  ObjectTurnCommitData,
  Value,
} from "./wire.js";

export interface ObjectContext<S> {
  readonly key: string;
  state: S;
}

type Immutable<T> =
  T extends ReadonlyMap<infer K, infer V> ? ReadonlyMap<K, Immutable<V>> :
  T extends ReadonlySet<infer V> ? ReadonlySet<Immutable<V>> :
  { readonly [K in keyof T]: Immutable<T[K]> };

export interface ObjectViewContext<S> {
  readonly key: string;
  readonly state: Immutable<S>;
}

type Methods<C> = Record<string, (ctx: C, input: any) => unknown>;
export type ObjectHandlers<S> = Methods<ObjectContext<S>>;
export interface ExclusiveObjectContext<S> extends ObjectContext<S> {
  readonly signal: AbortSignal;
}
export type ExclusiveObjectHandlers<S> = Methods<ExclusiveObjectContext<S>>;
export type ObjectViews<S> = Methods<ObjectViewContext<S>>;

type Synchronous<M extends Methods<any>> = {
  [K in keyof M]: Extract<ReturnType<M[K]>, PromiseLike<unknown>> extends never ? M[K] : never;
};

export interface ObjectDefinition<
  S, H extends ObjectHandlers<S>, V extends ObjectViews<S>,
  E extends ExclusiveObjectHandlers<S> = Record<never, never>,
> {
  readonly name: string;
  readonly initialState: S;
  readonly handlers: H;
  readonly exclusiveHandlers?: E;
  readonly views?: V;
}

/** Keep optimistic handlers synchronous and pure. Only exclusive handlers may await work. */
export function object<
  S, H extends ObjectHandlers<S>, V extends ObjectViews<S>,
  E extends ExclusiveObjectHandlers<S> = Record<never, never>,
>(
  definition: ObjectDefinition<S, H, V, E> & {
    handlers: Synchronous<H>;
    exclusiveHandlers?: ExclusiveObjectHandlers<S>;
    views: Synchronous<V>;
  },
): ObjectDefinition<S, H, V, E> & { readonly views: V };
export function object<S, H extends ObjectHandlers<S>, E extends ExclusiveObjectHandlers<S> = Record<never, never>>(
  definition: ObjectDefinition<S, H, never, E> & { handlers: Synchronous<H>; exclusiveHandlers?: ExclusiveObjectHandlers<S> },
): ObjectDefinition<S, H, Record<never, never>, E>;
export function object<
  S, H extends ObjectHandlers<S>, V extends ObjectViews<S>,
  E extends ExclusiveObjectHandlers<S> = Record<never, never>,
>(
  definition: ObjectDefinition<S, H, V, E>,
): ObjectDefinition<S, H, V, E> {
  validateIdentifier(definition.name, "name");
  for (const name of Object.keys(definition.exclusiveHandlers ?? {})) {
    validateIdentifier(name, "method");
    if (Object.hasOwn(definition.handlers, name)) throw new TypeError("Duplicate object handler");
  }
  return definition;
}

export interface ObjectCallOptions {
  /** Supply a stable ID to retain the result of this logical command across retries. */
  commandId?: string;
}

export class ObjectCommandConflictError extends Error {
  readonly code = "command_conflict";
  readonly status = 409;
  constructor() {
    super("Object command ID was already used for a different operation");
    this.name = "ObjectCommandConflictError";
  }
}

export class ObjectContentionError extends Error {
  constructor() {
    super("Object changed during every commit attempt");
    this.name = "ObjectContentionError";
  }
}

export function validateIdentifier(value: string, field: string): void {
  if (typeof value !== "string" || value === "" || value.includes("\0")) {
    throw new TypeError(`Object ${field} must be nonempty and contain no NUL bytes`);
  }
}

type Input<F extends (...args: any[]) => unknown> =
  Parameters<F> extends [] | [unknown] ? [input?: undefined] :
  Parameters<F> extends [unknown, unknown] ? [input: Parameters<F>[1]] :
  [input?: Parameters<F>[1]];

function invoke<C>(methods: Methods<C> | undefined, method: string, context: C, input: unknown): unknown {
  const handler = methods && Object.hasOwn(methods, method) ? methods[method] : undefined;
  if (typeof handler !== "function") throw new TypeError("Unknown object method");
  if (types.isAsyncFunction(handler) || types.isGeneratorFunction(handler)) {
    throw new TypeError("Object methods must be synchronous");
  }
  const result = handler(context, input);
  if (result != null && typeof (result as { then?: unknown }).then === "function") {
    void Promise.resolve(result).catch(() => undefined);
    throw new TypeError("Object methods must be synchronous");
  }
  return result;
}

const MAX_COMMIT_ATTEMPTS = 8;

export class ObjectHandle<
  S, H extends ObjectHandlers<S>, V extends ObjectViews<S>,
  E extends ExclusiveObjectHandlers<S> = Record<never, never>,
> {
  private readonly initialState: Value;

  constructor(
    private readonly network: Network,
    private readonly definition: ObjectDefinition<S, H, V, E>,
    readonly key: string,
    private readonly codec: Codec = defaultCodec,
  ) {
    validateIdentifier(definition.name, "name");
    validateIdentifier(key, "key");
    if (isProtectedCodec(codec)) {
      throw new TypeError("Durable objects do not support protected codecs");
    }
    this.initialState = encodeObject(this.codec, definition.initialState);
  }

  /** Reads a fresh snapshot without creating or committing the object. */
  async view<K extends keyof V & string>(
    method: K,
    ...args: Input<V[K]>
  ): Promise<ReturnType<V[K]>> {
    validateIdentifier(method, "method");
    const snapshot = await this.get({ name: this.definition.name, key: this.key });
    const state = this.state(snapshot) as Immutable<S>;
    return invoke(this.definition.views, method, { key: this.key, state }, args[0]) as ReturnType<V[K]>;
  }

  async call<K extends keyof H & string>(
    method: K,
    ...args: [...Input<H[K]>, options?: ObjectCallOptions]
  ): Promise<ReturnType<H[K]>> {
    return this.execute(method, args[0], args[1] ?? {}, false) as Promise<ReturnType<H[K]>>;
  }

  /** Wait for the key before running a handler. A lost turn never replays application code. */
  async callExclusive<K extends keyof (H & E) & string>(
    method: K,
    ...args: [...Input<(H & E)[K]>, options?: ObjectTurnOptions]
  ): Promise<Awaited<ReturnType<(H & E)[K]>>> {
    return this.execute(method, args[0], args[1] ?? {}, true) as Promise<Awaited<ReturnType<(H & E)[K]>>>;
  }

  private async execute(
    method: string, input: unknown, options: ObjectTurnOptions, exclusive: boolean,
  ): Promise<unknown> {
    validateIdentifier(method, "method");
    const { name } = this.definition;
    const { key } = this;
    const commandId = options.commandId;
    if (commandId !== undefined) validateIdentifier(commandId, "commandId");
    const identity = { name, key, ...(commandId === undefined ? {} : { commandId }) };
    const command = commandId === undefined ? undefined
      : canonicalEncode([name, key, method, ...(input === undefined ? [] : [input])]);
    const fingerprint = command === undefined ? undefined : createHash("sha256").update(command).digest("hex");
    const argument = command === undefined ? structuredClone(input) : (canonicalDecode(command) as unknown[])[3];

    const turn = exclusive ? await ObjectTurn.acquire(this.network, { name, key }, options) : undefined;
    try {
      return await this.update(method, identity, argument, fingerprint, turn);
    } finally {
      await turn?.close();
    }
  }

  private async update(
    method: string, identity: ObjectGetData, argument: unknown, fingerprint: string | undefined,
    turn: ObjectTurn | undefined,
  ): Promise<unknown> {
    const { handlers, exclusiveHandlers } = this.definition;
    for (let attempt = 0; attempt < MAX_COMMIT_ATTEMPTS; attempt++) {
      const snapshot = await this.get(identity);
      if (snapshot.receipt) {
        return this.recall(snapshot.receipt, fingerprint);
      }
      const context = { key: this.key, state: this.state(snapshot) };
      turn?.check();
      let result: unknown;
      if (turn && exclusiveHandlers && Object.hasOwn(exclusiveHandlers, method)) {
        const handler = exclusiveHandlers[method]!;
        if (types.isGeneratorFunction(handler)) throw new TypeError("Unsupported generator handler");
        const exclusive = Object.assign(context, { signal: turn.signal });
        result = await handler(exclusive, argument);
      } else {
        result = invoke(handlers, method, context, structuredClone(argument));
      }
      turn?.check();
      const commit: ObjectCommitData = {
        ...identity,
        expectedVersion: snapshot.version,
        state: encodeObject(this.codec, context.state),
        ...(fingerprint === undefined ? {} : {
          fingerprint,
          ...(result === undefined ? {} : { result: encodeObject(this.codec, result) }),
        }),
      };
      const outcome = await this.commit(turn ? { ...commit, turnToken: turn.token } : commit);
      if (outcome.committed === false && outcome.version > snapshot.version) {
        if (turn) throw new ObjectTurnLostError();
        continue;
      }
      if (outcome.committed !== true ||
        (!outcome.duplicate && outcome.version !== snapshot.version + 1) ||
        (outcome.receipt !== undefined && fingerprint === undefined) ||
        (outcome.duplicate && fingerprint === undefined)
      ) throw new Error("Invalid durable object commit response");
      if (!outcome.duplicate) turn?.markCommitted();
      if (fingerprint !== undefined) {
        return this.recall(outcome.receipt, fingerprint);
      }
      return result;
    }
    throw new ObjectContentionError();
  }

  private state(snapshot: ObjectGetResponseData): S {
    if (snapshot.version === 0) return decodeObject(this.codec, structuredClone(this.initialState)) as S;
    if (snapshot.state === undefined) throw new Error("Missing durable object state");
    return decodeObject(this.codec, snapshot.state) as S;
  }

  private recall(receipt: ObjectReceipt | undefined, fingerprint: string | undefined): unknown {
    if (!receipt || !fingerprint) throw new Error("Invalid durable object command receipt");
    if (receipt.fingerprint !== fingerprint) throw new ObjectCommandConflictError();
    return receipt.result === undefined ? undefined : decodeObject(this.codec, receipt.result);
  }

  private async get(data: ObjectGetData): Promise<ObjectGetResponseData> {
    const response = await this.network.send<ObjectGetData, ObjectGetResponseData>({
      kind: "object.get",
      head: { corrId: "", version: "" },
      data,
    });
    if (data.commandId === undefined && response.data.receipt !== undefined) {
      throw new Error("Unexpected durable object command receipt");
    }
    return response.data;
  }

  private async commit(data: ObjectCommitData | ObjectTurnCommitData): Promise<ObjectCommitResponseData> {
    try {
      const response = await this.network.send<ObjectCommitData, ObjectCommitResponseData>({
        kind: "turnToken" in data ? "object.turn.commit" : "object.commit",
        head: { corrId: "", version: "" },
        data,
      });
      return response.data;
    } catch (error) {
      if (objectConflict(error, "command_conflict")) throw new ObjectCommandConflictError();
      if (objectConflict(error, "turn_busy")) throw new ObjectTurnBusyError();
      if (objectConflict(error, "turn_lost")) throw new ObjectTurnLostError();
      throw error;
    }
  }
}

export function encodeObject(codec: Codec, value: unknown): Value {
  const encoded = codec.encode(value);
  if (Object.getPrototypeOf(codec) === JsonBase64Codec.prototype &&
    !isDeepStrictEqual(value, decodeObject(codec, encoded))) {
    throw new TypeError("Object state and retained results must round-trip through JSON");
  }
  return encoded;
}

export function decodeObject(codec: Codec, payload: Value): unknown {
  const value = codec.decode(payload);
  if (Object.getPrototypeOf(codec) === JsonBase64Codec.prototype) {
    if (!payload.data || !/^[A-Za-z0-9_-]+$/.test(payload.data)) {
      throw new TypeError("Invalid durable object JSON payload");
    }
    // JSON.parse alone accepts integers that lose precision across SDKs.
    canonicalEncode(value);
  }
  return value;
}

// Native NATS carries a structured code. Connect embeds the code in its message.
export function objectConflict(error: unknown, code: string): boolean {
  if (statusOf(error) !== 409) return false;
  const detail = (error as { response?: { data?: unknown } } | undefined)?.response?.data;
  return (isRecord(detail) && detail.code === code) ||
    (typeof detail === "string" && detail.includes(code)) ||
    (error instanceof Error && error.message.includes(code));
}
