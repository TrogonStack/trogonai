# Worker operational events

The worker exposes a small typed event stream for the questions an operator
needs answered while it is running: is work being admitted, is replay matching
the recorded history, how long do suspended runs wait, is ownership moving,
and is the observer keeping up?

Events are defined by `durable_nats_sdk.events`. Every event has a stable
snake_case name, a documented unit, and bounded dimensions. No event contains
a promise id, task id, origin, function name, workflow name, address, argument,
result, or error message.

## Registering an observer

`client.worker(event_observer=observer)` is the one registration option. The
observer receives one typed `OperationalEvent` value per event. It may be a
plain callable or an async callable. `worker.event_stats()` returns
`OperationalEventStats(dropped=..., failed=...)` for the process-local
counters.

```python
def observer(event) -> None:
    print(event.render())

worker = client.worker(event_observer=observer)
```

An async observer is driven on the dispatcher thread's private event loop:

```python
async def observer(event) -> None:
    await record(event)
```

## Event inventory

The `unit` column is the event's primary measurement. Fields with a different
unit are called out in the dimensions column.

| Event | Unit | Dimensions and measurements | Emitted when | Healthy system | Stalled system |
| --- | --- | --- | --- | --- | --- |
| `handler_admitted` | count | none | A `task.acquire` succeeds for an execute delivery | Admissions track offered work | No admissions while pending work exists |
| `handler_finished` | count | `outcome`: `completed`, `failed`, `suspended`, `released`, `lost_ownership`, or `abandoned` | An admitted handler ends | Outcomes advance and match application expectations | No completions, or repeated `lost_ownership` and `abandoned` |
| `replay_performed` | count | `replayed_steps` count; `matched` boolean | A handler answered at least one recorded journal step from the journal, or replay diverged | `replayed_steps` advances as runs resume | `matched=false` repeats, or replayed steps stay flat while work repeats |
| `wait_latency` | ms | `wait_ms` | A resume acquires a task that this same worker process suspended | Waits match application and timer expectations | Waits grow across runs |
| `ownership_lost` | count | `reason`: `fencing_conflict` | A heartbeat, settle, release, or suspend observes a recognized 409 fencing conflict | Rare conflicts | Repeated conflicts for the same work |

The `handler_finished` outcomes mean:

- `completed`: the server acknowledged a resolved `task.fulfill`.
- `failed`: the server acknowledged a rejected `task.fulfill`.
- `suspended`: the server acknowledged `task.suspend` and the attempt ended.
- `released`: the worker released the task, or left it for lease expiry after a
  release attempt.
- `lost_ownership`: a heartbeat or task mutation observed a fencing conflict.
- `abandoned`: the attempt ended without settlement, release, or suspension,
  such as an unrecognized reply or a non-fencing `task.suspend` refusal.

The observer counters are process-local and are not events:

| Counter | Meaning |
| --- | --- |
| `dropped` | Events not enqueued because the bounded queue was full or the dispatcher was closed |
| `failed` | Observer calls that raised, including async observers |

## Reading the events

`render()` returns the stable name, unit, and dimensions as `name=value` pairs:

```text
event=handler_admitted unit=count
event=handler_finished unit=count outcome=suspended
event=wait_latency unit=ms wait_ms=1500
event=replay_performed unit=count replayed_steps=1 matched=true
event=ownership_lost unit=count reason=fencing_conflict
```

`replayed_steps` counts recorded journal children answered from the journal:
settled steps, recorded `ctx.now`, `ctx.random`, and `ctx.uuid` values, durable
sleeps, and detached calls. External waits and version markers are not journal
steps. A run with no replayed steps and no divergence emits no
`replay_performed` event. `matched` is `false` when an identity, argument, or
unconsumed-journal check fails.

`wait_latency` starts when a successful `task.suspend` response is observed and
ends when the resuming `task.acquire` succeeds in the same worker process. The
worker keeps a bounded process-local map of 1024 suspension records and evicts
the oldest entry when it is full. A resume delivered to another worker, or
after a restart, emits no `wait_latency` event. The engine's task and execute
payloads carry no suspension timestamp; an awaited promise's `settledAt` is a
settlement time, not a suspension time. Measuring those resumes would require
a durable suspension timestamp in the task or execute data.

## Isolation guarantees

Observers are consumers, not participants in the workflow:

- `emit` uses a bounded queue with a default capacity of 1024 events. It never
  waits for an observer. When the queue is full, the event is dropped and the
  `dropped` counter increases.
- Observer calls run on a dedicated daemon thread. An exception is caught per
  event and increments `failed`; the thread continues with later events.
- Sync and async observers run on that thread. An async result is driven on a
  private event loop. An observer that never returns, sync or async, blocks
  only that thread. It cannot delay a handler, a settle, a heartbeat, or
  shutdown.
- Shutdown stops admission and waits at most 0.5 seconds for the dispatcher
  thread. If the queue is full at close, one queued event is discarded so the
  stop marker can be enqueued. A still-blocked observer is left to the process
  after that bound.
- With no observer, no dispatcher, queue, thread, or suspension tracker is
  created. Event sites check the dispatcher before constructing an event.
  Tests count event instances with `gc.get_objects()` before and after a run
  and assert the worker's event state stays `None`.
- Delivery is best effort. A full queue drops events, and there is no replay.
  Counters are process-local and are not persisted. There is one observer
  option and no per-observer counters.
- Events from concurrent handlers can interleave. There is no total order
  across handlers and no ordering guarantee across a process restart.
- One slow observer delays delivery to later observer calls on the shared
  dispatcher thread. If it never returns, the queue fills and later events are
  dropped until the process ends.

## What is deliberately not included

Events carry no identifiers or payloads so their cardinality stays bounded and
they cannot expose application data. There are no function names, run ids, task
ids, origins, arguments, results, or error messages. Events are immutable, so
an observer cannot mutate the event or the stored workflow state. Use `status`,
`replay`, or application correlation data to identify affected work after the
aggregate event points at the problem.

## What is not proven

- Cross-worker and post-restart wait latency is not measured. The SDK has no
  durable suspension timestamp.
- Event delivery is not durable and has no exactly-once guarantee.
- A slow observer's own side effects are not isolated from the application.
- An observer that aborts the process cannot be isolated.

## Rules and tests

| Rule | Test |
| --- | --- |
| Event names, units, dimensions, and enum values are closed | `test_event_inventory_is_bounded` |
| A resolved handler emits `handler_finished` with `completed` | `test_handler_completed_event` |
| A rejected handler emits `handler_finished` with `failed` | `test_handler_failed_event` |
| A retried handler emits `handler_finished` with `released` | `test_handler_released_event` |
| A suspended handler emits `handler_finished` with `suspended` | `test_handler_suspended_event` |
| A handler that stops without settlement, release, or suspension emits `abandoned` | `test_handler_abandoned_event` |
| A store read failure releases the handler | `test_store_unavailable_releases_handler` |
| An ambiguous reply abandons the handler | `test_ambiguous_reply_abandons_handler` |
| A server fault during settlement releases the handler | `test_fulfill_server_fault_releases_handler` |
| An unrecognized settlement reply abandons the handler | `test_fulfill_unknown_reply_abandons_handler` |
| A refused settlement abandons the handler | `test_fulfill_refusal_abandons_handler` |
| A settle fencing conflict emits one `ownership_lost` event | `test_fulfill_fencing_conflict_emits_ownership_lost_once` |
| A release fencing conflict emits `ownership_lost` | `test_release_fencing_conflict_emits_ownership_lost` |
| A suspend fencing conflict emits `ownership_lost` | `test_suspend_refused_fencing_conflict_emits_ownership_lost` |
| A heartbeat fencing conflict emits one `ownership_lost` event | `test_heartbeat_fencing_conflict_emits_ownership_lost_once` |
| A heartbeat fencing conflict emits `ownership_lost` even when settlement succeeds | `test_heartbeat_fencing_conflict_emits_ownership_lost` |
| Replay counts recorded journal steps and reports a match | `test_replay_performed_counts_journal_steps` |
| Replay without a tracker stays silent | `test_engine_without_tracker_replays_silently` |
| Replay divergence sets `matched` to false | `test_replay_performed_reports_divergence` |
| A worker emits `replay_performed` with `matched=false` on divergence | `test_replay_divergence_emits_replay_event` |
| Inline child replay counts into the parent tracker | `test_child_replay_counts_into_parent_tracker` |
| Argument divergence sets `matched` to false | `test_replay_args_divergence_marks_unmatched` |
| An unconsumed journal sets `matched` to false | `test_replay_unconsumed_journal_marks_unmatched` |
| A recorded detached call counts as a replayed step | `test_detached_replay_counts_recorded_call` |
| The in-process workflow emits the exact admission, wait, replay, and finish sequence | `test_wait_latency_event_sequence_end_to_end` |
| No wait event is emitted without a matching suspension record | `test_no_wait_latency_without_a_suspension_record` |
| A suspension record only matches the same task version | `test_suspension_tracker_requires_the_same_version` |
| A clock regression clamps wait latency to zero | `test_wait_latency_clock_regression_clamps_to_zero` |
| The suspension map evicts the oldest entry at its bound | `test_suspension_tracker_is_bounded` |
| Re-recording one task replaces its older suspension record | `test_suspension_tracker_replaces_same_task` |
| Invalid queue and suspension capacities are rejected | `test_invalid_capacities_are_rejected` |
| A full queue drops and counts | `test_full_queue_drops_and_counts` |
| Closing with a full queue still stops the dispatcher | `test_close_with_full_queue_stops_dispatcher` |
| Close waits for events the observer can still process | `test_close_waits_for_queued_events` |
| Closing twice waits once | `test_close_is_idempotent` |
| Emitting after close counts as dropped | `test_emit_after_close_counts_as_dropped` |
| The async observer event loop closes with the dispatcher | `test_async_observer_loop_is_closed_after_close` |
| Restarting a worker replaces the dispatcher | `test_restart_replaces_dispatcher` |
| Stopping clears suspension records | `test_stop_clears_suspension_records` |
| A throwing observer is counted and the dispatcher continues | `test_throwing_observer_is_counted` |
| `worker.event_stats()` exposes observer failures | `test_worker_event_stats_reports_observer_failures` |
| An async observer receives events | `test_async_observer_receives_events` |
| No observer allocates no event objects and creates no dispatcher | `test_no_observer_allocates_no_events` |
| Starting without an observer creates no dispatcher or suspension tracker | `test_no_observer_start_creates_no_dispatcher` |
| A fencing conflict without an observer emits nothing | `test_no_observer_fencing_stays_silent` |
| A generator run without an observer emits nothing | `test_no_observer_generator_stays_silent` |
| A suspension without an observer emits nothing | `test_no_observer_suspension_stays_silent` |
| A retry release without an observer emits nothing | `test_no_observer_release_stays_silent` |
| An unhandled handler error finishes as `abandoned` | `test_unhandled_failure_finishes_abandoned` |
| A successful release after heartbeat loss keeps the `lost_ownership` outcome | `test_release_after_heartbeat_loss_keeps_lost_outcome` |
| A never-returning sync observer does not delay handlers, settlement, heartbeats, or shutdown | `test_never_returning_observer_does_not_delay_handler_settle_or_heartbeat` |
| A never-returning async observer does not delay shutdown | `test_async_never_returning_observer_does_not_delay_shutdown` |
| Throwing and slow observers do not change outcomes or requests | `test_observer_modes_send_identical_requests` |
| The queue and suspension map capacities are 1024 | `test_default_queue_capacity_is_1024` |

## Owner decisions

- `event_observer` is a new public option on `client.worker(...)` and
  `Worker(...)`. Its default is `None`, which preserves the previous behavior.
- `Worker.event_stats()` is a new public method. It returns
  `OperationalEventStats(dropped, failed)`.
- The event queue capacity is 1024, the shutdown wait is 0.5 seconds, and the
  suspension map capacity is 1024. None is configurable through the one
  observer option.
- `abandoned` is a worker outcome for attempts that end without settlement,
  release, or suspension. The SDK sees only a recognized 409, so
  `fencing_conflict` is the only ownership-loss reason; the engine's
  `lease_expired` and `execution_limit_reached` reasons are not visible here.
- `wait_latency` is process-local. A cross-worker measurement needs a durable
  suspension timestamp in the task or execute data.
