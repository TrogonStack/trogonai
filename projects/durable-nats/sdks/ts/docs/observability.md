# Observability

## Worker operational events

The worker also exposes a bounded operational event stream for admission,
replay, wait latency, and ownership changes. It is separate from
`TraceCollector` and carries no identifiers or payloads. See
[operational-events.md](operational-events.md) for the event inventory,
observer option, isolation bounds, and limits.

## `TraceCollector` interface

The `TraceCollector` interface is defined in `src/trace.ts`. It is threaded
through the coroutine engine and called at each lifecycle event.

> Note: `TraceCollector` and `NoOpTraceCollector` are **not** re-exported
> from the package index (`@durable-nats/sdk`). Derive the collector type from
> the public `LocalOptions["trace"]` field, as shown below.

```ts
interface TraceCollector {
  /** A new child coroutine was spawned (before any execution). */
  spawn(id: string, fn: string, args: unknown[]): void;

  /** The coroutine started executing (after task acquisition). */
  run(id: string): void;

  /** A remote RPC call was dispatched via ctx.rpc(). */
  rpc(id: string): void;

  /** The coroutine suspended, awaiting the listed promise IDs. */
  suspend(id: string, awaitedIds: string[]): void;

  /** The coroutine was resumed after a dependency settled. */
  resume(id: string): void;

  /** The coroutine completed successfully. */
  return(id: string, value: unknown): void;

  /** The coroutine failed with the given error. */
  reject(id: string, err: unknown): void;
}
```

Each method receives `id` : the promise ID of the coroutine emitting the event.

## Default `NoOpTraceCollector`

The default collector discards all events. It is used automatically when no
`trace` option is supplied to `Client.connect()` or `Client.local()`.

```ts
import { Client } from "@durable-nats/sdk";

// Uses NoOpTraceCollector implicitly.
const client = Client.local({ group: "demo" });
```

## Plugging in a collector

Pass a `TraceCollector` implementation to the `trace` option:

```ts
import { Client } from "@durable-nats/sdk";
import type { LocalOptions } from "@durable-nats/sdk";

type TraceCollector = NonNullable<LocalOptions["trace"]>;

const client = Client.local({
  group: "instrumented",
  trace: myCollector,
});
```

The same option is available on `Client.connect()`.

## Recipe: stdout collector for development

Use this pattern during local development to see exactly what the engine does
for each workflow run.

```ts
import type { LocalOptions } from "@durable-nats/sdk";

type TraceCollector = NonNullable<LocalOptions["trace"]>;

class StdoutTraceCollector implements TraceCollector {
  spawn(id: string, fn: string, args: unknown[]): void {
    process.stdout.write(`[trace] spawn  ${id} fn=${fn} args=${JSON.stringify(args)}\n`);
  }

  run(id: string): void {
    process.stdout.write(`[trace] run    ${id}\n`);
  }

  rpc(id: string): void {
    process.stdout.write(`[trace] rpc    ${id}\n`);
  }

  suspend(id: string, awaitedIds: string[]): void {
    process.stdout.write(`[trace] suspend ${id} awaiting=${awaitedIds.join(",")}\n`);
  }

  resume(id: string): void {
    process.stdout.write(`[trace] resume ${id}\n`);
  }

  return(id: string, value: unknown): void {
    process.stdout.write(`[trace] return  ${id} value=${JSON.stringify(value)}\n`);
  }

  reject(id: string, err: unknown): void {
    const msg = err instanceof Error ? err.message : JSON.stringify(err);
    process.stdout.write(`[trace] reject  ${id} error=${msg}\n`);
  }
}
```

Wire it in:

```ts
import { Client } from "@durable-nats/sdk";

const client = Client.local({
  group: "demo",
  trace: new StdoutTraceCollector(),
});
```

Running a nested workflow with this collector produces output like:

```
[trace] run    wf-root
[trace] spawn  wf-root.0 fn=step1 args=[5]
[trace] run    wf-root.0
[trace] return  wf-root.0 value=10
[trace] return  wf-root value="result: 10"
```

## Event ordering

The engine guarantees the following event ordering for a successful local
coroutine:

1. `run(parentId)` : parent starts executing.
2. `spawn(childId, fnName, args)` : for each `ctx.step()` / `ctx.beginStep()` call.
3. `run(childId)` : child starts executing.
4. `return(childId, value)` or `reject(childId, err)` : child settles.
5. `return(parentId, value)` or `reject(parentId, err)` : parent settles.

For remote calls (`ctx.rpc()`):

1. `rpc(childId)` : task dispatched to remote worker.
2. `suspend(parentId, [childId, ...])` : parent suspends.
3. `resume(parentId)` : parent resumes (emitted by the worker on re-delivery;
   note that the current SDK does not emit `resume` automatically : implement
   it in your wrapper if needed).

> Note: the `resume` event is defined on the interface but is not emitted by
> the built-in coroutine engine today. Implement it in a wrapping layer if you
> need resume tracking.
