# Worker operational events

The worker exposes a small typed event stream for the questions an operator
needs answered from inside a worker process: is work being admitted, is replay
making progress, how long did a resumed wait take, and is ownership moving?

The stream is defined by `WorkerOperationalEvent` and is separate from
`TraceCollector`. Trace data contains identifiers, function names, arguments,
and results. Operational events never do. Every event has a stable
snake_case name, a documented unit, and bounded dimensions.

## Event inventory

The `unit` column is the event's primary measurement. Fields with a different
unit are called out in the dimensions column.

| Event | Unit | Dimensions and measurements | Emitted when | Healthy system | Stalled system |
| --- | --- | --- | --- | --- | --- |
| `handler_admitted` | count | none | `task.acquire` succeeds for a delivery | Admissions track offered work | No admissions while work is pending |
| `handler_finished` | count | `outcome`: `completed`, `failed`, `suspended`, `released`, or `lost_ownership` | An admitted attempt settles, suspends, releases for retry, or loses ownership | Outcomes advance and match application expectations | Repeated failures or releases, or no finishes after admissions |
| `replay_performed` | count | `recordedSteps` count; `matched`: `true` or `false` | A run with journal entries finishes replaying them, including a run that detects a mismatch | Replayed steps advance and match | `matched` is false, or replay repeats without progress |
| `wait_latency` | ms | `waitMs`; `resume`: `immediate` or `redelivery` | A suspension is continued in the same worker process | Wait time matches application expectations | Wait time grows across resumes |
| `ownership_lost` | count | `reason`: `lease_conflict` | A lease conflict removes the worker's right to settle or release an acquired task | Rare ownership losses | Repeated ownership losses |

`completed` means the root promise was fulfilled as resolved.
`failed` means the attempt ended in rejection or could not complete its
settlement path. `suspended` means `task.suspend` committed and the task is
waiting for a dependency. `released` means `task.release` committed for a
retry. `lost_ownership` means the worker abandoned the attempt after a lease
conflict.

`recordedSteps` is the number of journaled effect positions claimed during the
replay. External waits are dependencies rather than journal positions and are
not counted. `matched` is false when the SDK detects replay divergence through
`NondeterminismError`. It does not describe whether the application handler
later succeeded.

`waitMs` is measured with a monotonic clock. For `immediate`, the window starts
before `task.suspend` and ends when the response continues the same delivery.
For `redelivery`, the window starts after the successful suspension and ends
when the same worker acquires the delivery that continues it.

The SDK cannot distinguish lease expiry from an execution-limit release. It
observes the conflict that fences the attempt, so `lease_conflict` is the only
ownership-loss reason.

## Delivery counters

`worker.operationalEventStats()` returns a point-in-time snapshot:

| Counter | Unit | Meaning |
| --- | --- | --- |
| `dropped` | count | Events not delivered because the queue was full, the worker shut down with events queued, or an event was emitted after shutdown |
| `failed` | count | Observer calls that threw or returned a rejected promise |

The counters are process-local, are not persisted, and reset when the worker
starts again. There are no per-observer counters. Dropped and failed events do
not generate replacement events, because the delivery path that failed cannot
reliably report them.

## Registering observers

Pass one observer or an array through the single `operationalEvents` worker
option. An observer may be synchronous or return a promise.

```ts
import { Worker } from "@durable-nats/sdk";
import type { WorkerOperationalEvent } from "@durable-nats/sdk";

const worker = await Worker.connect({
  url: "nats://127.0.0.1:4222",
  group: "orders",
  pid: "orders-1",
  operationalEvents: (event: WorkerOperationalEvent) => {
    if (event.name === "handler_finished") {
      recordOutcome(event.outcome);
    }
  },
});

const stats = worker.operationalEventStats();
```

`Worker.createLocal` accepts the same option. The option is additive. Its
absence keeps the previous behavior.

## Isolation guarantees

Observers are consumers, not participants in workflow execution.

- Each worker dispatcher owns one bounded queue with a capacity of 1024
  events. Enqueueing never awaits an observer. When the queue is full, the new
  event is dropped and `dropped` increases.
- A single scheduled drain delivers events in emission order. One observer
  invocation is in flight at a time per dispatcher. A slow observer can let
  the queue fill, but cannot apply backpressure to a handler.
- A synchronous throw or asynchronous rejection is caught per observer call
  and increments `failed`. Later observers still receive the event, and later
  events continue on the same dispatcher.
- A returned promise that never settles leaves at most one invocation in
  flight. The queue remains bounded, and handler settlement, heartbeats, and
  worker shutdown do not await that promise.
- Events are frozen before delivery. Observers cannot mutate the event object
  seen by later observers, and they receive no workflow state.
- `worker.stop()` does not drain the observer queue and does not await an
  in-flight observer. Shutdown clears queued events, adds their number to
  `dropped`, stops scheduling, and returns without waiting for observer code.
  The observer shutdown bound is zero milliseconds.

With no `operationalEvents` option, the worker does not construct a dispatcher.
Emission sites use an optional call on an absent dispatcher, so the event
object is not constructed. A forced-GC heap check of 200,000 disabled
emission-site evaluations showed no retained heap growth. This measures the
emission idiom, not a full worker workload.

## Limits and what is not proven

- Delivery is best effort. A full queue drops events. There is no replay of
  dropped events and no exactly-once guarantee.
- Events from concurrent handlers can interleave. There is no total order
  across handlers, workers, or process restarts.
- Wait latency requires the suspension record held by the same worker. A
  replacement worker receives no suspension timestamp in `task.acquire` or the
  execute message, so it emits no `wait_latency` event rather than inventing
  one. The in-memory tracker holds at most 1024 suspensions and evicts the
  oldest entry when full. An evicted or cross-worker suspension produces no
  latency event.
- A synchronous observer that blocks the event loop cannot be isolated by a
  library running on that same event loop. The never-returning observer
  guarantee covers a returned promise that never settles, not a synchronous
  infinite loop or other CPU-bound observer code.
- The end-to-end coverage uses the in-process network. It does not establish
  latency distributions, delivery behavior, or timing on a real broker.
- There is no metrics exporter, metrics endpoint, event persistence, or
  per-observer health state.

## Why identifiers and payloads are excluded

No event contains a run id, task id, origin, function name, workflow name,
address, argument, result, error message, or payload. These values are
unbounded or can expose application data. They also make an operational stream
expensive to index. Use `TraceCollector` when correlated identifiers and
payloads are needed, and use the operational stream for aggregate worker
health.
