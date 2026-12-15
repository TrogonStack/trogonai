# Worker operational events

The worker exposes a small typed event stream for the questions an operator
needs answered from inside a worker process: is work being admitted, is replay
matching the recorded history, how long did a resumed wait take, and is
ownership moving?

Events are defined by `DurableNats.OperationalEvents`. Every event has a
stable snake_case name, a documented unit, and bounded dimensions. No event
contains a task id, function name, argument, result, error message, or payload.

## Event inventory

The `unit` column is the event's primary measurement. Fields with a different
unit are called out in the dimensions column.

| Event | Unit | Dimensions and measurements | Emitted when | Healthy system | Stalled system |
| --- | --- | --- | --- | --- | --- |
| `handler_admitted` | count | none | `task.acquire` succeeds for a delivery | Admissions track offered work | No admissions while work is pending |
| `handler_finished` | count | `outcome`: `completed`, `failed`, `suspended`, `released`, `lost_ownership`, or `abandoned` | An admitted handler ends | Outcomes advance and match application expectations | No completions, or repeated `lost_ownership` and `abandoned` |
| `replay_performed` | count | `replayed_steps` count; `matched`: `true` or `false` | A handler ends after answering at least one recorded journal step, or replay diverged | Replayed steps advance and match | `matched=false` repeats, or replayed steps stay flat while work repeats |
| `wait_latency` | ms | `wait_ms`; `resume`: `immediate` or `redelivery` | A suspension is continued in the same worker process | Wait time matches application and timer expectations | Wait time grows across resumes |
| `ownership_lost` | count | `reason`: `lease_conflict` | A heartbeat, settle, release, suspend, or abandonment observes a lease conflict | Rare conflicts | Repeated conflicts for the same work |

The `handler_finished` outcomes mean:

- `completed`: the engine acknowledged a resolved `task.fulfill`.
- `failed`: the handler rejected, or settlement failed without a lease
  conflict. A function registered without a retry policy rejects on its third
  failure.
- `suspended`: the engine acknowledged `task.suspend` and the attempt is
  waiting for a dependency.
- `released`: the worker released the task for retry, including when the
  release itself failed and the task was left for lease expiry.
- `lost_ownership`: a heartbeat or task mutation observed a lease conflict.
- `abandoned`: the attempt ended without settlement, release, or suspension,
  such as an unrecognized engine reply.

`replayed_steps` counts recorded journal children answered from the journal:
settled steps, recorded `Context.now`, `Context.random`, and `Context.uuid`
values, and durable sleeps. External waits and version markers are not journal
steps. A handler with no replayed steps and no divergence emits no
`replay_performed` event. `matched` is `false` when an identity, argument, or
unconsumed-journal check fails.

`wait_latency` is measured with a monotonic clock. For `redelivery`, the window
starts after the successful `task.suspend` response and ends when the same
worker acquires the delivery that continues it. For `immediate`, the window
starts before `task.suspend` and ends when a status 300 response continues the
same delivery. A negative clock result is clamped to zero.

The worker cannot distinguish lease expiry from an execution-limit release. It
observes the conflict that fences the attempt, so `lease_conflict` is the only
ownership-loss reason.

## Delivery counters

`DurableNats.Worker.operational_event_stats(worker)` returns a point-in-time
snapshot:

| Counter | Unit | Meaning |
| --- | --- | --- |
| `dropped` | count | Events not delivered because the bounded queue was full, the worker stopped with events queued, or an event was emitted after shutdown |
| `failed` | count | Observer calls that raised, threw, exited, or killed the dispatcher |

The counters are process-local, are not persisted, and reset when the worker
starts again. There are no per-observer counters. Dropped and failed events do
not generate replacement events, because the delivery path that failed cannot
reliably report them.

## Registering an observer

Pass one function, or a list of functions, through the single
`operational_events` worker option. Each function receives one typed event.

```elixir
observer = fn event ->
  case event do
    %DurableNats.OperationalEvents.HandlerFinished{outcome: outcome} ->
      MyApp.Metrics.count("worker.handler.finished", outcome)

    _ ->
      :ok
  end
end

{:ok, worker} =
  DurableNats.Worker.start_link(client, functions,
    group: "orders",
    operational_events: observer
  )

stats = DurableNats.Worker.operational_event_stats(worker)
```

The option is additive. Its absence preserves the previous behavior.

`DurableNats.OperationalEvents.render(event)` returns the stable name, unit,
and dimensions as `name=value` pairs:

```text
event=handler_admitted unit=count
event=handler_finished unit=count outcome=suspended
event=wait_latency unit=ms wait_ms=1500 resume=redelivery
event=replay_performed unit=count replayed_steps=1 matched=true
event=ownership_lost unit=count reason=lease_conflict
```

## Isolation guarantees

Observers are consumers, not participants in workflow execution.

- Each worker dispatcher owns one bounded queue with a capacity of 1024
  events. The count includes the event currently being delivered. Enqueueing
  never waits for an observer. When the queue is full, the new event is
  dropped and `dropped` increases.
- Observer calls run on a dedicated dispatcher process. A slow observer can
  let the queue fill, but cannot apply backpressure to a handler, a settle,
  a heartbeat, or shutdown.
- A raise, throw, or exit is caught per observer call and increments `failed`.
  Later observers still receive the event, and later events continue on the
  same dispatcher.
- An observer that kills the dispatcher is counted and a replacement
  dispatcher is started. Handler processes resolve the current dispatcher
  through a shared table, so they do not keep sending to the dead process.
- An observer that never returns blocks only the dispatcher. The queue fills
  and later events are dropped until the observer returns or the worker
  stops.
- Worker shutdown stops observer admission, adds the queued count to
  `dropped`, and kills the dispatcher without waiting. The observer shutdown
  bound is 0 ms. The existing handler-drain contract is unchanged.
- With no `operational_events` option, the worker creates no dispatcher, no
  queue, no suspension table, and no watchdog. Emission sites use a constant
  nil check, so the event value is not constructed.
- Event values are immutable. An observer receives no workflow state and
  cannot mutate the event seen by later observers.

The no-allocation check measures garbage-collection words reclaimed by a
tail-recursive loop of 200,000 disabled emission-site evaluations, compared
with an empty loop and a loop that constructs a dynamic tuple. In one run the
empty loop reclaimed 185 words, the disabled emission loop reclaimed 153
words, and the tuple-constructing loop reclaimed 1,000,025 words. The test
bounds those measurements rather than relying on the exact values.

## Limits and what is not proven

- Delivery is best effort. A full queue drops events. There is no replay of
  dropped events and no exactly-once guarantee.
- Events from concurrent handlers can interleave. There is no total order
  across handlers, workers, or process restarts.
- Wait latency is process-local. A resume on a replacement worker emits no
  `wait_latency` event because the task and execute payloads carry no
  suspension timestamp. Measuring those resumes would require a durable
  suspension timestamp in the task or execute data.
- The suspension table holds at most 1024 task records and evicts the oldest
  entry when full. An evicted record produces no latency event.
- A slow observer delays delivery to later observers on the shared
  dispatcher. If it never returns, the queue fills and later events are
  dropped until the process ends or the worker stops.
- Observer side effects are not isolated from the application. An observer
  that halts the VM cannot be isolated.
- The end-to-end coverage uses an in-process fake transport and broker. It
  does not establish latency distributions or delivery behavior on a real
  broker.
- There is no metrics exporter, metrics endpoint, event persistence, or
  per-observer health state.

## What is deliberately not included

No event contains a run id, task id, origin, function name, workflow name,
address, argument, result, error message, or payload. These values are
unbounded or can expose application data. They also make an operational
stream expensive to index. Use application logs and correlation data to
identify the affected work after the aggregate event points at the problem.

## Rules and tests

| Rule | Test |
| --- | --- |
| Event names, units, dimensions, and enum values are closed | `test_event_inventory_is_bounded` |
| Event constructors reject unknown dimensions | `test_event_constructors_reject_unknown_dimensions` |
| A resolved handler emits `handler_finished` with `completed` | `test_handler_completed_event` |
| A rejected handler emits `handler_finished` with `failed` | `test_handler_failed_event` |
| A retried handler emits `handler_finished` with `released` | `test_handler_released_event` |
| A suspended handler emits `handler_finished` with `suspended` | `test_handler_suspended_event` |
| A handler that ends without settlement, release, or suspension emits `abandoned` | `test_handler_abandoned_event` |
| A lease conflict emits `ownership_lost` and finishes `lost_ownership` | `test_handler_lost_ownership_event` |
| A heartbeat fencing conflict emits one `ownership_lost` event and finishes `lost_ownership` | `test_heartbeat_fencing_conflict_emits_ownership_lost` |
| An acquire failure emits no events | `test_handler_acquire_failure_emits_no_events` |
| An acquire failure clears a stale suspension record | `test_acquire_failure_clears_suspension_record` |
| Replay counts settled journal steps and reports a match | `test_replay_performed_counts_journal_steps` |
| Replay tracking is disabled unless an observer is configured | `test_replay_tracking_disabled_by_default` |
| A pending journal entry is not counted as a replayed step | `test_pending_journal_step_is_not_counted` |
| Replay divergence sets `matched` to false | `test_replay_divergence_marks_unmatched` |
| An unconsumed journal sets `matched` to false | `test_replay_unconsumed_journal_marks_unmatched` |
| A resume without a suspension record emits no wait event | `test_no_wait_latency_without_a_suspension_record` |
| A suspension record only matches the same task version | `test_suspension_tracker_requires_the_same_version` |
| A clock regression clamps wait latency to zero | `test_wait_latency_clock_regression_clamps_to_zero` |
| A status 300 continuation emits `wait_latency` with `resume=immediate` | `test_wait_latency_immediate_resume` |
| The suspension map evicts the oldest entry at its bound | `test_suspension_tracker_is_bounded` |
| Re-recording one task replaces its older suspension record | `test_suspension_tracker_replaces_same_task` |
| The queue and suspension capacities are 1024 | `test_default_queue_capacity_is_1024` |
| A full queue drops and counts | `test_full_queue_drops_and_counts` |
| A throwing observer is counted and later observers and events continue | `test_throwing_observer_is_counted` |
| A slow observer does not block emission | `test_slow_observer_does_not_block_emit` |
| An observer that kills the dispatcher is counted and replaced | `test_observer_crash_does_not_delay_worker` |
| A replacement dispatcher is reflected in worker state | `test_dispatcher_restart_updates_worker_state` |
| A never-returning observer does not delay a handler, settle, heartbeat, or shutdown | `test_never_returning_observer_does_not_delay_handler_settle_or_heartbeat` |
| Throwing, slow, and absent observers produce identical outcomes and requests | `test_observer_modes_send_identical_requests` |
| Shutdown counts queued events as dropped | `test_shutdown_counts_queued_events_as_dropped` |
| Emitting after shutdown counts as dropped | `test_emit_after_shutdown_counts_as_dropped` |
| Emitting after admission closes counts as dropped | `test_emit_after_accepting_closed_counts_as_dropped` |
| Emitting with a deleted dispatcher table counts as dropped | `test_emit_with_deleted_dispatcher_table_counts_as_dropped` |
| Shutdown kills the dispatcher | `test_shutdown_kills_dispatcher` |
| Shutdown closes admission | `test_shutdown_closes_admission` |
| Shutdown removes the dispatcher monitor | `test_shutdown_removes_dispatcher_monitor` |
| Shutdown deletes the dispatcher table | `test_shutdown_deletes_dispatcher_table` |
| Restarting a dispatcher clears pending and in-flight accounting | `test_reset_counters_clears_pending_and_in_flight` |
| The in-flight marker clears after delivery | `test_in_flight_cleared_after_delivery` |
| The queue drains after an observer returns | `test_queue_drains_after_observer_returns` |
| An abrupt worker exit kills the dispatcher | `test_abrupt_worker_exit_kills_dispatcher` |
| Starting without an observer creates no dispatcher or suspension table | `test_no_observer_start_creates_no_dispatcher` |
| A handler without an observer does not touch event state | `test_no_observer_handler_does_not_touch_event_state` |
| A handler without an observer has no run tracking | `test_no_observer_handler_has_no_run_tracking` |
| An acquire failure without an observer does not touch event state | `test_no_observer_acquire_failure_does_not_touch_event_state` |
| The disabled emission site does not allocate | `test_no_observer_emission_site_does_not_allocate` |
| `Worker.operational_event_stats/1` exposes observer failures | `test_worker_operational_event_stats_reports_observer_failures` |
| An invalid observer option is rejected | `test_invalid_observer_option_is_rejected` |
| An invalid observer list is rejected | `test_invalid_observer_list_is_rejected` |
| An empty observer list creates no dispatcher | `test_empty_observer_list_creates_no_dispatcher` |
| The in-process workflow emits the exact admission, wait, replay, and finish sequence | `test_wait_latency_event_sequence_end_to_end` |

## Owner decisions

- `operational_events` is a new public option on `Worker.start_link/3`. Its
  default is `nil`, which preserves the previous behavior. It accepts one
  1-arity function or a list of them.
- `Worker.operational_event_stats/1` is a new public function. It returns
  `%{dropped: non_neg_integer(), failed: non_neg_integer()}`.
- The queue capacity is 1024, the suspension-table capacity is 1024, and the
  observer shutdown wait is 0 ms. None is configurable through the one
  observer option.
- `abandoned` is a worker outcome for attempts that end without settlement,
  release, or suspension. The SDK sees only a recognized 409, so
  `lease_conflict` is the only ownership-loss reason; the engine's
  `lease_expired` and `execution_limit_reached` reasons are not visible here.
- `:telemetry` is not a dependency. The observer option already provides the
  isolation and bounded delivery contract. A `:telemetry` adapter can be
  added on top if the application wants those events, but a `:telemetry`-only
  design would not provide the queue and isolation by itself.
- `wait_latency` is process-local. A cross-worker measurement needs a durable
  suspension timestamp in the task or execute data.
