# Resource bounds for finished runs

This note records what the Python SDK retains after fixed workloads reach
quiescence, which structures stay bounded, and how to repeat the measurement.
The workloads cover a parent that suspends on a remote child and resumes, a
caller that abandons a result wait, a busy worker stopping, and a client
closing. The offline measurements use the in-process network. The live
measurement uses a real broker and engine.

The offline measurements come from `tests/test_resource_bounds.py` and are
pinned in `tests/fixtures/resource_bounds/plateau.json`. The live measurement
comes from `tests/test_resource_bounds_live.py`. They describe the tested
single-process, single-broker configuration only.

## What the SDK releases

### Result waits

`Handle.result()` creates one inbox subscription, one re-registration loop,
and one polling task per wait. A wait that settles, times out, or is cancelled
unsubscribes the inbox and finishes both tasks before the wait returns. The
re-registration interval is 60 seconds by default; a cancelled or finished
wait leaves no timer or subscription behind.

The in-process network removes an unsubscribed subscription from its subject
list and drops an empty subject. A closed subscription therefore cannot be
reached by a later delivery, and a new worker on the same network starts with
only its own subscription.

The engine side keeps one listener address per client and promise until the
promise settles. A timeout or cancellation ends the SDK side, but the engine
has no unregister operation. Settlement removes the address and emits the
unblock. An abandoned wait that is still pending therefore retains its
listener address until the run completes; repeated waits for the same run
share the one address.

### Worker stop

A drained `worker.stop()` cancels deliveries waiting for a concurrency permit,
waits for admitted handlers, cancels their heartbeat loops, unsubscribes the
delivery subject, drains background unsubscribe tasks, removes the worker's
connection listener, and closes the event dispatcher. The `start()` task is
created by the caller; the measurement awaits it after stop, at which point no
worker task, timer, heartbeat loop, subscription, or connection listener
remains.

A finite stop deadline is a different contract. It can return an unknown
outcome while handlers are still running. That path is covered by the
readiness guide and is outside these drained-stop measurements.

### Client and network close

Closing an application-owned local network clears its subscriptions, listener
addresses, callbacks, and connection listeners. Closing a client closes the
network when the client owns it. A worker that stops first removes its own
connection listener, so stopping and starting workers does not accumulate
listeners on a shared network.

## Deliberately retained state

- The engine's logical promises and tasks remain after a run finishes. The
  in-process network mirrors that state; it is not SDK process bookkeeping and
  is not cleared by client close. The
  [engine guide](../../../docs/resource-bounds.md) measures the same growth
  separately.
- A worker keeps its registry, retry policies, dependencies, and group
  identity for its lifetime. These are configuration, not per-delivery state.
- Application retry counters stay bounded at 10,000 tasks and evict the least
  recently failed task. A successful settlement forgets the task. A task
  released for another attempt can retain its counter until settlement or
  eviction.
- Suspension tracking is bounded at 1,024 entries. The operational event queue
  is bounded at 1,024 events. Both are cleared when the worker stops.
- Outage accounting uses the known request operation names plus `other`, so a
  long outage cannot create unbounded keys.

## Measured values

### Suspend and resume

The workload is a parent that creates a targeted child through
`ctx.lfc.run`, suspends, resumes when the child settles, and settles. N is 4
finished cycles and 2N is 8 cycles on one worker.

Before the cleanup, each finished cycle left one closed inbox subscription in
the in-process network. The counts below include those retained subscription
objects.

| Measurement | Start | After 4, before fix | After 8, before fix |
| --- | ---: | ---: | ---: |
| Subscription objects | 1 | 5 | 9 |
| Live subscriptions | 1 | 1 | 1 |
| Listener addresses | 0 | 0 | 0 |
| Callbacks | 0 | 0 | 0 |
| Connection listeners | 1 | 1 | 1 |
| Queued subscription messages | 0 | 0 | 0 |
| Pending tasks | 1 | 1 | 1 |
| Active timers | 1 | 0 | 0 |
| Heartbeat loops | 0 | 0 | 0 |
| Worker task and wait sets | 0 | 0 | 0 |

After the cleanup, the plateau is identical at N and 2N and equals the start.
The start has one live worker subscription and the caller-created `start()`
task. The worker's other counters stay at zero.

| Measurement | Start | After 4 | After 8 |
| --- | ---: | ---: | ---: |
| Subscription objects | 1 | 1 | 1 |
| Live subscriptions | 1 | 1 | 1 |
| Listener addresses | 0 | 0 | 0 |
| Callbacks | 0 | 0 | 0 |
| Connection listeners | 1 | 1 | 1 |
| Queued subscription messages | 0 | 0 | 0 |
| Pending tasks | 1 | 1 | 1 |
| Active timers | 0 | 0 | 0 |
| Heartbeat loops | 0 | 0 | 0 |
| Worker task and wait sets | 0 | 0 | 0 |
| Worker failed-attempt and suspension counts | 0 | 0 | 0 |

The fixture stores the full process, network, and worker snapshots, including
the one live worker subscription and the one pending `start()` task.

### Abandoned result waits

The workload creates distinct pending external promises, abandons one result
wait per promise with a 10 ms deadline, then settles every promise. N is 4
waits and 2N is 8 waits.

Before the cleanup, each abandoned wait left a closed inbox subscription and
its listener address remained until settlement.

| Measurement | After waits, before fix | After completion, before fix |
| --- | ---: | ---: |
| Subscription objects at N | 4 | 4 |
| Subscription objects at 2N | 8 | 8 |
| Live subscriptions | 0 | 0 |
| Listener addresses at N | 4 | 0 |
| Listener addresses at 2N | 8 | 0 |
| Pending tasks | 0 | 0 |
| Active timers | 0 | 0 |

After the cleanup, the subscription objects are gone when the wait ends. The
listener addresses stay until the runs settle, then reach zero. Client close
also reaches zero subscriptions, listener addresses, callbacks, connection
listeners, queued messages, tasks, and timers.

| Measurement | After waits | After completion | After close |
| --- | ---: | ---: | ---: |
| Subscription objects at N or 2N | 0 | 0 | 0 |
| Live subscriptions | 0 | 0 | 0 |
| Listener addresses at N | 4 | 0 | 0 |
| Listener addresses at 2N | 8 | 0 | 0 |
| Callbacks | 0 | 0 | 0 |
| Connection listeners | 0 | 0 | 0 |
| Queued subscription messages | 0 | 0 | 0 |
| Pending tasks | 0 | 0 | 0 |
| Active timers | 0 | 0 | 0 |

The cancellation variant cancels an unbounded `result()` wait while the run is
pending. Before the cleanup, a cancelled wait returned with three pending
tasks, one active timer, one live subscription, and one retained subscription
object. After the cleanup, `result()` awaits its cancelled children, so the
same immediate measurement is zero pending tasks, zero timers, zero
subscriptions, and zero live subscriptions. The listener address remains
until the run settles.

### Busy worker stop

The workload starts three deliveries with a concurrency limit of one. One
handler is in flight and two deliveries wait for a permit. Stop begins before
the handler is released. The queued deliveries are cancelled and the admitted
handler drains.

Before the cleanup, the stopped worker left a closed subscription and its
connection listener behind. A replacement worker therefore saw two
subscription objects and two connection listeners.

| Measurement | Start, before fix | After stop, before fix | Replacement start, before fix |
| --- | ---: | ---: | ---: |
| Subscription objects | 1 | 1 | 2 |
| Live subscriptions | 1 | 0 | 1 |
| Connection listeners | 1 | 1 | 2 |
| Pending tasks | 1 | 1 | 1 |
| Active timers | 1 | 1 | 1 |
| Heartbeat loops | 0 | 0 | 0 |

After the cleanup, stop removes the delivery subscription and connection
listener. The replacement starts with the same counts as the first worker.
After the caller awaits `start()`, no task, timer, heartbeat, subscription, or
listener remains.

| Measurement | Start | After stop | Replacement start | After close |
| --- | ---: | ---: | ---: | ---: |
| Subscription objects | 1 | 0 | 1 | 0 |
| Live subscriptions | 1 | 0 | 1 | 0 |
| Connection listeners | 1 | 0 | 1 | 0 |
| Pending tasks | 1 | 0 | 1 | 0 |
| Active timers | 0 | 0 | 0 | 0 |
| Heartbeat loops | 0 | 0 | 0 | 0 |
| Worker active, queued, held, unsubscribe, and finalizer counts | 0 | 0 | 0 | 0 |

### Client close after the workloads

The close workload runs a suspend/resume cycle and one abandoned wait, stops
the worker, then closes the client. Before the cleanup, close left three
subscription objects, one listener address, and one connection listener. After
the cleanup, all process, network, and worker counters are zero.

### Live engine

The live workload repeats the same suspend/resume cycle four and eight times
against a real engine. Counts include the NATS client's own background tasks,
so the absolute values differ from the offline measurement. The invariant is
that the after counts equal the start counts.

| Measurement | Start | After 4 | After 8 |
| --- | ---: | ---: | ---: |
| Subscription objects | 1 | 1 | 1 |
| Live subscriptions | 1 | 1 | 1 |
| Connection listeners | 2 | 2 | 2 |
| Pending tasks | 5 | 5 | 5 |
| Active timers | 1 | 1 | 1 |
| Heartbeat loops | 0 | 0 | 0 |
| Worker active, queued, held, and unsubscribe counts | 0 | 0 | 0 |
| Worker failed-attempt and suspension counts | 0 | 0 | 0 |

The two connection listeners are the lazy connection wrapper and the connected
NATS transport, each holding the worker callback once. Engine-side listener
addresses are not visible from the SDK and are covered by the engine guide.

## Rules and tests

| Rule | Test |
| --- | --- |
| Finished suspend/resume cycles leave the same SDK counts at N and 2N | `test_suspend_resume_plateau_is_independent_of_finished_cycles` |
| An abandoned wait leaves no SDK subscription, task, timer, or listener after the run completes | `test_abandoned_result_waits_leave_nothing_after_completion` |
| A cancelled result wait releases its tasks and subscription before returning | `test_cancelled_result_wait_releases_tasks_before_returning` |
| A drained worker stop leaves no worker task, timer, heartbeat, subscription, or listener | `test_busy_worker_stop_leaves_no_worker_resources` |
| Cancelling `worker.start()` releases its delivery subscription and connection listener | `test_cancelled_worker_start_releases_its_connection_listener` |
| The stop finalizer removes the connection listener even before `start()` returns | `test_finish_stop_unregisters_the_connection_listener` |
| Closing the in-process network clears pending listener and callback registrations | `test_network_close_clears_pending_registrations` |
| Local subscriptions report queued messages until unsubscribed | `test_subscription_counters_observe_queued_messages` |
| Worker counters observe retry, event, and finalizer state | `test_worker_counters_observe_retry_event_and_finalizer_state` |
| Process counters observe pending tasks and active timers | `test_process_counters_observe_pending_tasks_and_timers` |
| The active-task join drains background unsubscribe tasks | `test_join_active_drains_background_unsubscribe_tasks` |
| NATS transports release connection listeners on removal and close | `test_nats_transports_release_connection_listeners` |
| Closing a client releases network and process resources | `test_client_close_releases_network_and_process_resources` |
| A live engine run returns the SDK counts to their start at N and 2N | `test_live_suspend_resume_returns_sdk_resources_to_start` |
| Application retry counters evict at their capacity | `test_evicts_the_least_recently_failed_task_past_capacity` |
| Suspension tracking is bounded | `test_suspension_tracker_is_bounded` |
| The event queue and suspension capacities are 1,024 | `test_default_queue_capacity_is_1024` |
| Outage accounting keys are bounded | `test_outage_operation_and_reason_vocabularies_are_bounded` |
| Repeated waits reuse one listener address | `test_listener_addresses_are_stable_and_waits_leave_no_residue` |

## How to rerun

From `sdks/python`:

```sh
mise exec -- uv run --frozen --extra dev pytest -q tests/test_resource_bounds.py -s
```

The `RESOURCE_MEASURE` lines show the measured snapshots. To regenerate the
fixture after an intentional workload change, copy the plateau values into
`tests/fixtures/resource_bounds/plateau.json` and rerun the test.

Build the engine from the repository root, then run the live test with live
tests enabled and required:

```sh
mise exec -- cargo build --locked --bin durable-nats
DURABLE_NATS_E2E=1 DURABLE_NATS_LIVE_REQUIRED=1 \
  mise exec -- uv run --frozen --extra dev pytest -q \
  tests/test_resource_bounds_live.py -s
```

The `RESOURCE_LIVE_MEASURE` line shows the start and after snapshots. The live
harness owns its broker and engine and removes them on exit.

## What was not measured

- Process memory, allocator retention, broker disk usage, and garbage
  collection timing.
- Clustered brokers, concurrent workers, schedules, detached children, and
  cross-version restore.
- Engine-side listener retention from the SDK's point of view. The engine
  guide covers engine resources; the offline in-process network exposes its
  listener addresses directly. The [engine guide](../../../docs/resource-bounds.md)
  is the reference for broker and engine state.
- A worker stop that reaches a finite deadline with handlers still running.
- Cancelled timer handles waiting in the event loop's scheduled heap. Active
  timer counts include only non-cancelled handles.
- Broker-side stream messages, consumers, and key-value state. Those are
  measured by the engine's resource-bounds suite.
