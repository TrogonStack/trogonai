/**
 * Trace / observability interface for the durable coroutine engine.
 *
 * Thread a TraceCollector through Client.connect({ trace: ... }) or
 * Client.local({ trace: ... }). The default is NoOpTraceCollector,
 * which discards all events.
 *
 * Implementors can record spans, emit metrics, or log structured events.
 */

export interface TraceCollector {
  /** A new coroutine was spawned (before any execution). */
  spawn(id: string, fn: string, args: unknown[]): void;

  /** The coroutine started executing (after acquiring a task). */
  run(id: string): void;

  /** A remote RPC call was dispatched. */
  rpc(id: string): void;

  /** The coroutine suspended, awaiting the given promise IDs. */
  suspend(id: string, awaitedIds: string[]): void;

  /** The coroutine was resumed after a dependency settled. */
  resume(id: string): void;

  /** The coroutine completed successfully with the given value. */
  return(id: string, value: unknown): void;

  /** The coroutine failed with the given error. */
  reject(id: string, err: unknown): void;
}

/** Default no-op collector: discards every event. */
export class NoOpTraceCollector implements TraceCollector {
  spawn(_id: string, _fn: string, _args: unknown[]): void {}
  run(_id: string): void {}
  rpc(_id: string): void {}
  suspend(_id: string, _awaitedIds: string[]): void {}
  resume(_id: string): void {}
  return(_id: string, _value: unknown): void {}
  reject(_id: string, _err: unknown): void {}
}

/** Singleton no-op instance used as the default throughout the SDK. */
export const noOpTrace: TraceCollector = new NoOpTraceCollector();
