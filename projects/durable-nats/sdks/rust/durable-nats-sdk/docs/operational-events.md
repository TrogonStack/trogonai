# Worker operational events

The worker exposes a small typed event stream for the questions an operator
needs answered from inside a worker process: is work being admitted, is replay
matching the recorded history, how long do resumed waits take, and is
ownership moving?

Events are defined by `durable_nats_sdk::events::WorkerOperationalEvent`.
Every event has a stable snake_case name, a documented unit, and bounded
dimensions. No event contains a promise id, task id, origin, function name,
workflow name, address, argument, result, error message, or payload.

## Registering an observer

`Worker::with_operational_events(observer)` is the one worker option. The
observer receives one typed event per call and runs on a dedicated dispatcher
thread.

```rust
use durable_nats_sdk::events::{WorkerOperationalEvent, WorkerEventStats};
use durable_nats_sdk::worker::{Registry, Worker, WorkerConfig};

let worker = Worker::new(config, Registry::new(), transport, deps)
    .with_operational_events(|event: &WorkerOperationalEvent| {
        if let WorkerOperationalEvent::HandlerFinished { outcome } = event {
            record_outcome(*outcome);
        }
    });

let stats: WorkerEventStats = worker.operational_event_stats();
```

`Client::with_operational_events(observer)` applies the same option to workers
started by the client. `Client::operational_event_stats()` and
`Worker::operational_event_stats()` return a point-in-time snapshot. The option
is additive. Its absence preserves the previous behavior.

One observer is registered per worker. An application that needs several
consumers can fan out from that observer.

## Event inventory

The `unit` column is the event's primary measurement. Fields with a different
unit are called out in the dimensions column.

| Event | Unit | Dimensions and measurements | Emitted when | Healthy system | Stalled system |
| --- | --- | --- | --- | --- | --- |
| `handler_admitted` | count | none | `task.acquire` succeeds for a delivery | Admissions track offered work | No admissions while work is pending |
| `handler_finished` | count | `outcome`: `completed`, `failed`, `suspended`, `released`, `lost_ownership`, or `abandoned` | An admitted attempt ends | Outcomes advance and match application expectations | No finishes after admissions, or repeated losses and abandonments |
| `replay_performed` | count | `replayed_steps` count; `matched`: `true` or `false` | A handler answered at least one recorded journal step, or replay diverged | Replayed steps advance and match | `matched=false` repeats, or replayed steps stay flat while work repeats |
| `wait_latency` | ms | `wait_ms` | A resume acquires a task that this same worker process suspended | Waits match application and timer expectations | Waits grow across resumes |
| `ownership_lost` | count | `reason`: `lease_conflict` | A heartbeat or task mutation observes a fencing conflict | Rare conflicts | Repeated conflicts for the same work |

The `handler_finished` outcomes mean:

- `completed`: the server acknowledged a resolved `task.fulfill`.
- `failed`: the server acknowledged a rejected `task.fulfill`.
- `suspended`: the server acknowledged `task.suspend` and the attempt ended in
  suspension.
- `released`: the worker attempted `task.release`, including when the release
  failed and the task was left for lease expiry.
- `lost_ownership`: a heartbeat or task mutation observed a fencing conflict.
- `abandoned`: the attempt ended without settlement, release, or suspension,
  such as an unrecognized reply.

`replayed_steps` counts recorded journal children answered from the preloaded
journal: settled steps and RPCs, recorded `ctx.now`, `ctx.random`, `ctx.uuid`,
and `ctx.flush` values, durable sleeps, and detached calls. Inline child steps
count toward the same attempt. External waits and version markers do not claim
journal positions. A pending journal entry is not counted. `matched` is
`false` when identity, argument, or unconsumed-journal checks find
nondeterminism. An attempt with no replayed steps and no divergence emits no
`replay_performed` event.

`wait_latency` starts after the successful `task.suspend` response and ends
when the same worker acquires the redelivery that continues it. The worker
keeps a bounded process-local map of 1024 suspension records and evicts the
oldest entry when it is full. A resume delivered to another worker, or after
a restart, emits no `wait_latency` event. A status 300 continuation does not
suspend the task and emits no `wait_latency` event. The engine's task and
execute payloads carry no suspension timestamp; measuring those resumes would
require a durable suspension timestamp in the task or execute data.

The SDK cannot distinguish lease expiry from an execution-limit release. It
observes the conflict that fences the attempt, so `lease_conflict` is the only
ownership-loss reason. One task version reports at most one ownership-loss
event; the dedup record holds 1024 entries and starts over when full.

## Reading the events

`render()` returns the stable name, unit, and dimensions as `name=value`
pairs:

```text
event=handler_admitted unit=count
event=handler_finished unit=count outcome=suspended
event=wait_latency unit=ms wait_ms=1500
event=replay_performed unit=count replayed_steps=1 matched=true
event=ownership_lost unit=count reason=lease_conflict
```

## Delivery counters

`operational_event_stats()` returns a point-in-time snapshot:

| Counter | Unit | Meaning |
| --- | --- | --- |
| `dropped` | count | Events not delivered because the queue was full, the dispatcher was closed, shutdown discarded them, or an event was emitted after shutdown |
| `failed` | count | Observer calls that panicked |

The counters are process-local, are not persisted, and reset when the worker
starts again. There are no per-observer counters. Dropped and failed events do
not generate replacement events, because the delivery path that failed cannot
reliably report them.

## Isolation guarantees

Observers are consumers, not participants in workflow execution.

- Each worker dispatcher owns one bounded queue with a capacity of 1024
  events. The event currently being delivered is not counted. `emit` locks
  only to enqueue and never waits for an observer. When the queue is full, the
  new event is dropped and `dropped` increases.
- Observer calls run on one dedicated thread in emission order per worker. A
  slow observer can let the queue fill, but cannot apply backpressure to a
  handler, a settle, a heartbeat, or shutdown.
- A panic is caught per observer call and increments `failed`. Later events
  continue on the same dispatcher.
- An observer that never returns blocks only the dispatcher thread. The queue
  fills and later events are dropped until the observer returns or the worker
  stops.
- `shutdown` stops admission, discards queued events, adds their number to
  `dropped`, and returns without joining the dispatcher thread. The observer
  shutdown bound is zero milliseconds.
- With no observer, the worker creates no dispatcher, queue, thread, or
  suspension tracker. Event construction is guarded by a constant `Option`
  check. A thread-local counting allocator measured 200,000 disabled
  `with_attempt` evaluations: the event-building closure ran zero times and
  the allocation count was zero. This measures the emission idiom, not a full
  worker workload.
- Events are passed by shared reference. An observer cannot mutate the event
  seen by later code and receives no workflow state.

## What is deliberately not included

No event contains a run id, task id, origin, function name, workflow name,
address, argument, result, error message, or payload. These values are
unbounded or can expose application data. They also make an operational stream
expensive to index. Use application logs and correlation data to identify the
affected work after the aggregate event points at the problem.

## What is not proven

- Cross-worker and post-restart wait latency is not measured. The SDK has no
  durable suspension timestamp.
- Event delivery is best effort. A full queue drops events, there is no replay
  of dropped events, and there is no exactly-once guarantee.
- Events from concurrent handlers can interleave. There is no total order
  across handlers, workers, or process restarts.
- One slow observer delays delivery to later observer calls on the shared
  dispatcher thread. If it never returns, later events are dropped until the
  worker stops or the process ends.
- A slow observer's own side effects are not isolated from the application.
  An observer that aborts the process cannot be isolated.
- The end-to-end coverage uses an in-process network. It does not establish
  latency distributions, delivery behavior, or timing on a real broker.
- There is no metrics exporter, metrics endpoint, event persistence, or
  per-observer health state.

## Rules and tests

| Rule | Test |
| --- | --- |
| Event names, units, dimensions, and enum values are closed | `event_inventory_is_bounded` |
| The default queue and suspension capacities are 1024 | `default_capacities_are_1024` |
| A resolved handler emits `handler_finished` with `completed` | `wait_latency_event_sequence_end_to_end` |
| A rejected handler emits `handler_finished` with `failed` | `handler_failed_event` |
| A retried handler emits `handler_finished` with `released` | `handler_released_event` |
| A suspended handler emits `handler_finished` with `suspended` | `wait_latency_event_sequence_end_to_end` |
| A handler that ends without settlement, release, or suspension emits `abandoned` | `handler_abandoned_event` |
| A fencing conflict emits one `ownership_lost` event and finishes `lost_ownership` | `handler_lost_ownership_event` |
| An acquire conflict for work this worker does not hold emits nothing | `acquire_conflict_emits_no_events` |
| Replay counts recorded journal steps and reports a match | `wait_latency_event_sequence_end_to_end` |
| Replay counts recorded values, flush, detached calls, and sleeps | `replay_counts_recorded_effects` |
| Replay divergence sets `matched` to false | `replay_divergence_emits_replay_event` |
| A pending journal entry is not counted as a replayed step | `replay_does_not_count_pending_journal_steps` |
| A status 300 continuation emits no wait event | `replay_does_not_count_pending_journal_steps` |
| A resume on a replacement worker emits no wait event | `wait_latency_is_not_emitted_on_a_replacement_worker` |
| Restarting a worker resets the counters | `restart_resets_event_stats` |
| Resetting the stats slot clears the previous run's snapshot | `stats_slot_reset_clears_last_snapshot` |
| The in-process workflow emits the exact admission, wait, replay, and finish sequence | `wait_latency_event_sequence_end_to_end` |
| A release conflict finishes `lost_ownership` | `release_conflict_finishes_lost_ownership` |
| A heartbeat fencing conflict emits `ownership_lost` | `heartbeat_fencing_conflict_emits_ownership_lost` |
| The first terminal outcome wins, except that loss of ownership overrides it | `handler_finished_outcome_precedence_is_first_then_lost` |
| A suspension record only matches the same task version | `suspension_tracker_requires_the_same_version` |
| The suspension map evicts the oldest entry at its bound | `suspension_tracker_is_bounded` |
| Re-recording one task replaces its older suspension record | `suspension_tracker_replaces_same_task` |
| Taking a suspension record removes it | `suspension_tracker_take_removes_entry` |
| Shutdown clears suspension records | `shutdown_clears_suspension_records` |
| The ownership dedup record stays bounded | `ownership_dedup_is_bounded` |
| A full queue drops the new event and counts it | `full_queue_drops_and_counts` |
| Emitting after shutdown counts as dropped | `emit_after_shutdown_counts_as_dropped` |
| Shutdown counts queued events as dropped | `shutdown_counts_queued_events_as_dropped` |
| Shutdown discards queued events instead of delivering them | `shutdown_discards_queued_events` |
| A blocked observer does not block emission | `slow_observer_does_not_block_emit` |
| A throwing observer is counted and later events continue | `throwing_observer_is_counted_and_dispatcher_continues` |
| `operational_event_stats()` exposes observer failures | `worker_event_stats_reports_observer_failures` |
| Throwing, slow, and absent observers produce identical outcomes and requests | `observer_modes_send_identical_requests` |
| A never-returning observer does not delay handlers, settlement, or shutdown | `never_returning_observer_does_not_delay_handler_settle_or_shutdown` |
| A never-returning observer does not delay heartbeats | `never_returning_observer_does_not_delay_heartbeat` |
| Shutdown does not wait for an observer that never returns | `shutdown_does_not_wait_for_never_returning_observer` |
| Shutdown releases an idle observer | `shutdown_releases_idle_observer` |
| Disabled emission neither builds events nor allocates | `disabled_emission_does_not_allocate_or_build_events` |
| The client observer option defaults to zero counters | `client_observer_option_defaults_to_no_stats` |

## Owner decisions

- `Worker::with_operational_events`, `Client::with_operational_events`, and the
  `operational_event_stats` methods are new public API. The option defaults to
  no observer.
- `WorkerOperationalEvent`, `HandlerOutcome`, `OwnershipLossReason`,
  `WorkerEventObserver`, `WorkerEventStats`, and the capacity constants are
  new public types. The enums are `#[non_exhaustive]`.
- The queue capacity is 1024, the suspension-map capacity is 1024, the
  ownership dedup capacity is 1024, and the observer shutdown bound is zero
  milliseconds. None is configurable through the one observer option.
- `abandoned` is a worker outcome for attempts that end without settlement,
  release, or suspension. The SDK sees only a recognized 409, so
  `lease_conflict` is the only ownership-loss reason; the engine's
  `lease_expired` and `execution_limit_reached` reasons are not visible here.
- `wait_latency` is process-local. A cross-worker measurement needs a durable
  suspension timestamp in the task or execute data. A status 300 immediate
  continuation is not a suspension and has no event.
- `tracing` spans and the `metrics` crate convention were considered. The
  observer option is the delivery contract because it provides bounded
  isolation and drop/failure counters directly. Existing `tracing` log lines
  and outage summaries are unchanged.
