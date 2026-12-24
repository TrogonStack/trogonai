# Resource bounds for finished runs and stopped workers

This guide records what the Rust SDK retains after fixed workloads reach
quiescence, which structures stay bounded, and how to repeat the measurement.
The workloads cover a parent that suspends on a child timer and resumes, a
caller that abandons a result wait, a busy worker stopping, and a client or
network closing. The offline measurements use the in-process `LocalNetwork`
fake. The live measurement uses a real broker and engine through
`tests/support/live_harness.rs`.

The offline measurements come from `tests/resource_bounds_test.rs` and are
pinned in `tests/fixtures/resource_bounds/plateau.json`. The live measurement
comes from `tests/resource_bounds_live_test.rs`. They describe the tested
single-process, single-broker configuration only.

## Counter inventory

The counters count SDK-owned objects and entries. They are not heap or
allocator measurements. The hooks are `#[doc(hidden)]` and named for tests.

| Resource | Counter |
| --- | --- |
| Reply and worker subscriptions | `LocalNetwork.__resource_counts_for_test`, `CountingNetwork.active_subscriptions` |
| Subject entries and queued subscription messages | `LocalNetwork.__resource_counts_for_test` |
| Engine listener addresses and callbacks | `LocalNetwork.__resource_counts_for_test` |
| Fake durable promises, tasks, execute queue, schedules, cron handles | `LocalNetwork.__resource_counts_for_test` |
| Worker retry entries, active attempts, probe state, outage maps | `Client.__resource_counts_for_test`, `Worker.__resource_counts_for_test` |
| Active sleeps, intervals, timeouts, timer loops | `__test_resource_counters::snapshot` |
| Dispatcher threads, heartbeat loops and entries, handler tasks | `__test_resource_counters::snapshot` |
| Delivery dedupe, suspension tracker, ownership dedupe, event queue | `__test_resource_counters::snapshot` |
| Spawned Tokio tasks | `tokio::runtime::Handle::metrics().num_alive_tasks()` |
| Shared network ownership | `Arc::strong_count` |

The offline tests use `ResourceNetwork`, a thin wrapper over `LocalNetwork`.
It publishes execute messages to the worker subject and drains the fake
engine's execute queue before measuring. The live test uses
`CountingNetwork` around `ConnectNetwork` and counts active subscriptions
with a drop guard.

## Fixed suspend and resume

The workload is a parent that calls a locally registered child. The child
calls `ctx.sleep`, which suspends the root task on a durable timer. The timer
settles, the engine redelivers the root, replay observes the settled timer,
and the root settles. N is 4 cycles and 2N is 8 cycles on one worker. The
test drains the fake execute queue after each cycle.

Before the cleanup, each result wait left its closed inbox subscription in
the local network's subject map. The worker subscription was the one live
entry.

| Measurement | Start | N before fix | 2N before fix |
| --- | ---: | ---: | ---: |
| Subject entries | 0 | 5 | 9 |
| Subscription senders | 0 | 5 | 9 |
| Live subscriptions | 0 | 1 | 1 |
| Listener addresses | 0 | 0 | 0 |
| Fake promises | 0 | 12 | 24 |
| Fake tasks | 0 | 4 | 8 |

The cleanup removes a subject entry when its last stream drops. The current
plateau is identical at N and 2N. One live worker subscription and one
probe timer loop are expected while the worker runs. With an operational
observer configured, one dispatcher thread is also expected.

| Measurement | Start | N | 2N |
| --- | ---: | ---: | ---: |
| Subject entries | 0 | 1 | 1 |
| Subscription senders | 0 | 1 | 1 |
| Live subscriptions | 0 | 1 | 1 |
| Queued subscription messages | 0 | 0 | 0 |
| Listener addresses and callbacks | 0 | 0 | 0 |
| Fake promises | 0 | 12 | 24 |
| Fake tasks | 0 | 4 | 8 |
| Execute queue | 0 | 0 | 0 |
| Active sleeps | 0 | 1 | 1 |
| Active intervals | 0 | 0 | 0 |
| Timer loops | 0 | 1 | 1 |
| Dispatcher threads | 0 | 1 | 1 |
| Heartbeat loops and tasks | 0 | 0 | 0 |
| Handler tasks | 0 | 0 | 0 |
| Delivery dedupe entries | 0 | 0 | 0 |
| Suspension and ownership entries | 0 | 0 | 0 |
| Event queue entries | 0 | 0 | 0 |
| Spawned Tokio tasks | 0 | 2 | 2 |

The fake promises and tasks are durable state, not SDK process bookkeeping.
Each finished cycle adds three promises (root, child, and timer) and one
task. The [engine guide](../../../docs/resource-bounds.md) measures the same
kind of logical growth in the engine.

After the worker stops, the worker subscription, probe timer, dispatcher
thread, heartbeat, handler tasks, and dedupe entries are zero. The
`suspend_resume` fixture records the running plateau; the test also measures
the stopped snapshot.

## Abandoned result waits

Each wait targets a distinct pending external promise and ends at a 10 ms
caller deadline. N is 4 waits and 2N is 8 waits. The engine listener address
is registered before the deadline and remains until the promise settles
because the wire protocol has no unregister operation.

Before the cleanup, each abandoned wait left a closed inbox subscription in
the subject map. The listener address remained until settlement.

| Measurement | N before fix | 2N before fix | N after waits | 2N after waits |
| --- | ---: | ---: | ---: | ---: |
| Subject entries | 4 | 8 | 0 | 0 |
| Subscription senders | 4 | 8 | 0 | 0 |
| Live subscriptions | 0 | 0 | 0 | 0 |
| Listener addresses | 4 | 8 | 4 | 8 |
| Active sleeps, intervals, timeouts, timer loops | 0 | 0 | 0 | 0 |
| Spawned Tokio tasks | 0 | 0 | 0 | 0 |

After settlement, every listener address is zero. The per-process counts are
identical at N and 2N both after the waits and after completion. Client close
does not erase fake durable listener state if the application keeps the
network.

The cancellation variant aborts a waiter instead of using a deadline. After
the abort, the subscription, timer, and task are gone and the listener
address remains until settlement.
`cancelled_result_wait_releases_tasks_before_returning` covers this.

## Busy worker stop

The workload uses `max_concurrency = 1`. One handler is in flight, two
deliveries wait for a permit, and a fourth delivery is published immediately
before shutdown so stop can observe a half-processed delivery. Stop drains
admitted handlers, drops the queued deliveries, and retires heartbeat,
probe, and subscription state.

| Measurement | Start | Busy | After stop before fix | After stop now |
| --- | ---: | ---: | ---: | ---: |
| Subject entries | 0 | 1 | 1 | 0 |
| Subscription senders | 0 | 1 | 1 | 0 |
| Live subscriptions | 0 | 1 | 0 | 0 |
| Queued subscription messages | 0 | 0 | 0 | 0 |
| Probe stop registered | no | yes | yes | no |
| Delivery probe registered | no | yes | yes | no |
| Active attempts | 0 | 1 | 0 | 0 |
| Active sleeps | 0 | 1 | 0 | 0 |
| Active intervals | 0 | 1 | 0 | 0 |
| Heartbeat loops and tasks | 0 | 1 | 0 | 0 |
| Handler tasks | 0 | 3 | 0 | 0 |
| Delivery dedupe entries | 0 | 3 | 0 | 0 |
| Spawned Tokio tasks | 0 | 6 | 0 | 0 |
| Shared network strong count | 4 | 8 | 5 | 4 |

After stop, dropping the client leaves the two test-owned references to the
application-owned network. A replacement worker starts with the same
subscription, timer, and probe counts as the first worker and stops to the
same zero state.

The retry failure ledger is intentionally not cleared by stop. It is
worker-local telemetry behind `retry_attempt`; a fresh client and registry
start at zero. With run-wide accounting the task record owns the budget while
the ledger remains process-local telemetry. Existing retry tests cover that
behavior.

## Client and network close

The close workload runs a suspend/resume cycle and an abandoned wait, settles
the wait, stops the worker, drops the client, and drops the test transport.

| Measurement | Before fix | After fix |
| --- | ---: | ---: |
| Subject entries after workloads | 2 | 0 |
| Subscription senders after workloads | 2 | 0 |
| Probe stop registered after stop | yes | no |
| Delivery probe registered after stop | yes | no |
| Shared network strong count after workloads | 5 | 4 |
| Shared network strong count after dropping client and transport | 2 | 1 |
| SDK sleeps, intervals, timeouts, loops, tasks, threads | 0 | 0 |

The remaining network reference is the test's own `Arc`. Dropping it releases
the fake network. Fake durable promises and tasks remain in that network
until it is dropped; they are not SDK process state.

## Live engine

The live test runs the same suspend/resume workload with a real engine and a
unique worker group. Two warm-up cycles establish the NATS and HTTP
connections before the baseline. N is 4 cycles and 2N is 8 cycles.

| Measurement | Start | N | 2N | Stopped |
| --- | ---: | ---: | ---: | ---: |
| Active subscriptions | 1 | 1 | 1 | 0 |
| Shared network strong count | 7 | 7 | 7 | 3 |
| Active attempts | 0 | 0 | 0 | 0 |
| Probe stop and delivery probe registered | yes | yes | yes | no |
| Active sleeps | 1 | 1 | 1 | 0 |
| Active intervals | 0 | 0 | 0 | 0 |
| Active timeouts | 0 | 0 | 0 | 0 |
| Timer loops | 1 | 1 | 1 | 0 |
| Dispatcher threads | 1 | 1 | 1 | 0 |
| Heartbeat loops and tasks | 0 | 0 | 0 | 0 |
| Handler tasks | 0 | 0 | 0 | 0 |
| Delivery dedupe, suspension, ownership, event queue entries | 0 | 0 | 0 | 0 |
| Runtime tasks | 9 | 9 | 9 | 7 |

Runtime tasks include the NATS and HTTP clients' own background tasks, so
their exact value can move by a few between samples. The live test compares
them with a tolerance of four and requires every SDK counter to match
exactly. After the client and network are dropped, the test waits for the
runtime task count to reach zero and checks that the SDK timer, thread,
heartbeat, and handler counters are zero.

## Bounds and deliberately retained state

- The `LocalNetwork` subject map holds one entry per live subscription. The
  drop guard removes the subject when its last stream ends. Queued messages
  belong to the live subscription and are zero at quiescence.
  `dropped_subscription_senders_do_not_accumulate`,
  `suspend_resume_plateau_is_independent_of_finished_cycles`, and
  `cancelled_result_wait_releases_tasks_before_returning` cover this.
- One listener address per transport and promise is retained by the engine
  until settlement. Different promises use different addresses, and
  repeated waits for one pending run reuse one address.
  `listener_addresses_are_stable_per_transport_and_promise` and
  `repeated_waits_reuse_one_listener_address` cover this.
- The retry failure ledger holds at most 10,000 unresolved task ids. At the
  bound it clears before inserting a new id. Success, final rejection, and
  ownership loss forget an id. `failure_ledger_stays_bounded` covers the cap.
- Suspension tracking holds at most 1,024 entries and evicts the oldest. The
  operational event queue holds at most 1,024 events. Ownership dedupe holds
  at most 1,024 entries and is cleared on shutdown. The warned ownership
  set holds at most 1,024 entries. `suspension_tracker_is_bounded`,
  `default_capacities_are_1024`, `ownership_dedup_is_bounded`,
  `shutdown_clears_ownership_dedupe_records`, and
  `ownership_warning_record_stays_bounded` cover these bounds.
- Request outage failure maps use the fixed operation vocabulary plus
  `other`. Delivery outage uses the same bounded operation set. Stop clears
  both maps. `outage_counts_use_the_bounded_operation_vocabulary` and
  `finish_stop_releases_probe_and_outage_state` cover this.
- Delivery dedupe entries exist only for active deliveries and are bounded
  by admitted in-flight handlers, not by traffic history.
  `busy_worker_stop_leaves_no_worker_resources` covers this.
- Worker registry, retry policy, dependencies, and group identity live for
  the worker or client lifetime. They are configuration, not per-run state.
- The fake engine's promises, tasks, execute queue, schedules, and listener
  addresses are durable state. They are not cleared by client close. The
  execute queue is drained before measuring, so its zero is an explicit
  test action rather than a claim about engine outboxes.

## Rules and tests

| Rule | Test |
| --- | --- |
| Finished suspend/resume cycles leave the same SDK counts at N and 2N | `suspend_resume_plateau_is_independent_of_finished_cycles` |
| Abandoned waits leave no SDK subscription, task, timer, or listener after completion | `abandoned_result_waits_leave_nothing_after_completion` |
| A cancelled result wait releases its task and subscription before returning | `cancelled_result_wait_releases_tasks_before_returning` |
| A drained worker stop leaves no worker task, timer, heartbeat, subscription, or listener | `busy_worker_stop_leaves_no_worker_resources` |
| Stop releases probe and outage state | `finish_stop_releases_probe_and_outage_state` |
| Client close releases network and process resources | `client_close_releases_network_and_process_resources` |
| The live N and 2N workloads return SDK counters to their start | `live_suspend_resume_returns_sdk_resources_to_start` |
| Dropped local subscriptions remove their subject | `dropped_subscription_senders_do_not_accumulate` |
| Retry failure telemetry is bounded | `failure_ledger_stays_bounded` |
| Subscription queue and schedule counters observe their resources | `subscription_queue_counter_observes_pending_messages`, `schedule_counters_observe_cron_lifecycle` |
| Callback counters observe a suspended parent | `callback_counter_observes_suspended_parent` |
| Test-only counters observe event, suspension, ownership, and warning entries | `test_only_counters_observe_entries_and_cleanup` |
| Suspension tracking and event queue capacities are 1,024 | `default_capacities_are_1024` |
| Suspension tracking evicts at its bound | `suspension_tracker_is_bounded` |
| Ownership dedupe is bounded and cleared on shutdown | `ownership_dedup_is_bounded`, `shutdown_clears_ownership_dedupe_records` |
| Warned ownership loss is bounded | `ownership_warning_record_stays_bounded` |
| Outage operation keys are bounded | `outage_counts_use_the_bounded_operation_vocabulary` |
| Repeated waits reuse one listener and leave no residue | `repeated_waits_reuse_one_listener_address` |
| Listener addresses are stable per transport and promise | `listener_addresses_are_stable_per_transport_and_promise` |

## How to rerun

From `sdks/rust/durable-nats-sdk`:

```sh
mise exec -- cargo test --test resource_bounds_test -- --test-threads=1
```

To print the measured snapshots, set `DURABLE_RESOURCE_BOUNDS_MEASURE=1` and
use `--nocapture`. To regenerate the fixture after an intentional workload
change, copy the measured values into
`tests/fixtures/resource_bounds/plateau.json`.

Build the engine from the repository root, then run the live test with live
tests required:

```sh
mise exec -- cargo build --locked --bin durable-nats
DURABLE_NATS_E2E_BINARY=/path/to/durable-nats \
DURABLE_NATS_LIVE_REQUIRED=1 \
  mise exec -- cargo test --test resource_bounds_live_test -- --ignored
```

The live harness owns its broker, engine, and watchdog and removes them on
exit. The test also runs as part of the full ignored live suite.

## What is not proven

- Process heap size, allocator retention, native buffers, and broker disk
  usage are not measured. The counters describe SDK-owned records, handles,
  tasks, timers, subscriptions, and threads.
- Engine state, stream retention, consumer counts, and collector behavior
  are measured by the engine resource-bounds suite, not here.
- Engine-side listener retention is inferred from the register protocol and
  its deduplication rule. The offline fake exposes its listener map
  directly; the live test does not inspect engine internals.
- Worker stop is measured for a drained stop. A finite deadline that expires
  while user code is still running reports an unknown outcome and cannot
  make that handler disappear.
- The live measurement uses one local broker and one engine. Clustered
  brokers, remote accounts, schedules, detached children, and multiple
  engines are not exercised.
- Runtime task counts include third-party client tasks and use a tolerance.
  The exact SDK counters are the primary evidence.
- A blocking operational-event observer is intentionally not joined. The
  measured dispatcher thread exits for a non-blocking observer; a blocking
  observer can outlive worker shutdown by design.
