# Resource bounds for finished runs and stopped workers

This guide records what the Elixir SDK retains after a fixed suspend and
resume workload, after callers abandon result waits, after a busy worker
stops, and after a client or connection closes. The offline measurements use
the in-process fakes used by the existing tests. The live measurement uses a
real broker and engine through `test/support/live_harness.ex`.

The measurements come from `test/durable_nats/resource_bounds_test.exs` and
`test/e2e/resource_bounds_e2e_test.exs`. Exact values are pinned in
`test/fixtures/resource_bounds/plateau.json`. They describe the tested
single-process, single-broker configuration only.

## Counter inventory

The counters count processes, subscriptions, timers, and table entries. They
are not heap measurements.

| Resource | Counter |
| --- | --- |
| Worker delivery, monitor, pending, running, and held entries | `Worker.resource_counts_for_test/1` |
| Worker retry, suspension, dispatcher, and event-queue entries | `Worker.resource_counts_for_test/1` and the `ets_tables` owner scan |
| Worker readiness probe, resubscribe, and probe-child state | `Worker.resource_counts_for_test/1` |
| Worker process owner and task supervisor | `Worker.resource_counts_for_test/1` |
| Handler, heartbeat, and probe children | `task_children` from the worker's task supervisor |
| Worker, process-owner, and supervisor links, monitors, and mailbox lengths | `Process.info/2` in the worker counter hook |
| Direct test children and registered names | `ResourceBoundsSupport.direct_children/1` and `registered_names/1` |
| Offline NATS subscriptions and queued subscriber messages | `FakeNats.snapshot/1` |
| Live Gnat receivers, request receivers, ping timer, and connection pids | `LazyNats.resource_counts_for_test/1` |
| Engine listener addresses | The fake engine's registered listener set |
| Retained fake durable state | The fake engine's promises, tasks, and request counts |

The SDK-owned `Process.send_after` timers are read from worker state. Gnat's
one ping timer is counted per connected Gnat process. Heartbeat loops use
`receive ... after`, which the BEAM does not expose as a timer list, so they
are counted as task-supervisor children instead. No total VM process count or
`:erlang.memory` reading is used as evidence.

## Fixed suspend and resume

The workload is a root workflow that calls `Context.run` on a child, suspends,
resumes after the child settles, and resolves. One warm-up cycle establishes
the connection and the readiness probe. N is 4 measured cycles and 2N is 8
measured cycles on one worker.

The before-fix measurement already had the same plateau, so this workload
needed no cleanup change.

| Measurement | Start | N = 4 | 2N = 8 |
| --- | ---: | ---: | ---: |
| Worker monitors | 0 | 0 | 0 |
| Pending deliveries | 0 | 0 | 0 |
| Running handlers | 0 | 0 | 0 |
| Held deliveries | 0 | 0 | 0 |
| Task-supervisor children | 0 | 0 | 0 |
| Retry table entries | 0 | 0 | 0 |
| Suspension table entries | 0 | 0 | 0 |
| Operational event queue entries | 0 | 0 | 0 |
| Dispatcher table entries | 1 | 1 | 1 |
| Readiness probe timer | 1 | 1 | 1 |
| Resubscribe timer | 0 | 0 | 0 |
| Worker NATS subscriptions | 1 | 1 | 1 |
| Inbox subscriptions | 0 | 0 | 0 |
| Queued subscriber messages | 0 | 0 | 0 |
| Worker links / monitors | 1 / 2 | 1 / 2 | 1 / 2 |
| Process-owner links / monitors | 1 / 1 | 1 / 1 | 1 / 1 |
| Task-supervisor links / monitors | 1 / 0 | 1 / 0 | 1 / 0 |
| Worker message queue | 0 | 0 | 0 |
| Direct test children | 3 | 3 | 3 |
| Registered names | 0 | 0 | 0 |
| Fake engine promises | 2 | 10 | 18 |
| Fake engine tasks | 2 | 10 | 18 |
| Fake engine requests | 10 | 50 | 90 |

The fake engine records are durable state outside the SDK's process
bookkeeping. They grow by exactly two promises and two tasks per finished
cycle, which is the same logical-growth shape the
[engine guide](../../../docs/resource-bounds.md) measures.

## Abandoned result waits

Each wait uses a distinct pending workflow and a 100 ms caller deadline. The
wait's poll and listener processes are gone after the wait ends. The engine
side keeps one listener address per client and promise until the promise
settles because the wire protocol has no unregister operation.

| Measurement | N = 4 after waits | N = 4 after completion | N = 8 after waits | N = 8 after completion |
| --- | ---: | ---: | ---: | ---: |
| Direct test children | 2 | 2 | 2 | 2 |
| NATS subscriptions | 0 | 0 | 0 | 0 |
| Inbox subscriptions | 0 | 0 | 0 | 0 |
| Queued subscriber messages | 0 | 0 | 0 | 0 |
| Registered names | 0 | 0 | 0 | 0 |
| Engine listener addresses | 4 | 0 | 8 | 0 |
| Fake engine promises | 4 | 4 | 8 | 8 |
| Fake engine requests | 12 | 16 | 24 | 32 |

The baseline before the waits has zero for every row except the two direct
test children, which are the fake NATS holder and fake engine. Settlement
removes the listener addresses and changes no SDK count.

The listener inbox is derived from the client origin, connection holder, and
promise ID. Repeated waits for one pending run therefore use one address, and
the engine deduplicates the registration. The existing
`one thousand waits reuse one listener and leave no local subscriptions` test
pins that bound.

The cancellation variant kills the caller while it waits. After cancellation
the NATS subscription count is zero and direct children are back to baseline;
one engine listener address remains until the run settles. The caller's poll
and listener children are linked, so caller death terminates them and the
fake NATS subscription monitor removes the inbox subscription.

## Busy worker stop

The busy workload has one admitted handler in flight, one delivery waiting
for a concurrency permit, and one heartbeat child. Stop begins before the
handler is released.

| Measurement | Start | Before stop | Immediately after, before fix | Immediately after, current | Quiescent |
| --- | ---: | ---: | ---: | ---: | ---: |
| Worker alive | yes | yes | no | no | no |
| Process owner alive | yes | yes | yes | no | no |
| Task supervisor alive | yes | yes | yes | no | no |
| Worker monitors | 0 | 1 | n/a | n/a | n/a |
| Pending deliveries | 0 | 1 | n/a | n/a | n/a |
| Running handlers | 0 | 1 | n/a | n/a | n/a |
| Held deliveries | 0 | 2 | n/a | n/a | n/a |
| Task-supervisor children | 0 | 2 | n/a | n/a | n/a |
| Readiness probe timer | 0 | 1 | n/a | n/a | n/a |
| Worker NATS subscriptions | 1 | 1 | 0 | 0 | 0 |
| Direct test children | 3 | 3 | 2 | 2 | 2 |
| Registered names | 0 | 0 | 0 | 0 | 0 |

Before the fix, the worker was gone when `Worker.stop/2` returned but its
process owner and task supervisor survived until the owner's monitor observed
the worker's exit. The cleanup now does this:

- `Worker.stop/2` waits for the worker process to exit after a successful
  drained reply. That wait shares the timeout given to `stop/2`, so a worker
  that stalls while tearing down cannot hold the caller past its budget.
- `Worker.finalize_stop/2` calls `WorkerProcessOwner.shutdown/2`.
- The process owner stops the task supervisor, which terminates handler,
  heartbeat, and probe children, then exits. It waits for those children to
  finish exiting before it replies, so a slow handler task is gone by the time
  `stop/2` returns. The worker's own `DOWN` wait covers the owner and
  supervisor.

The half-processed variant stops while `task.acquire` is still blocked. Before
stop it has one monitor, one running delivery, one held delivery, one task
child, and one worker subscription. Immediately after stop the worker,
process owner, and task supervisor are dead, direct children drop from 3 to
2, NATS subscriptions drop to 0, and registered names stay at 0. A replacement
worker on the same fake network has one worker subscription, zero monitors,
zero task children, and fresh process-owner and task-supervisor pids.

## Reconnecting and closing

A lazy connection reconnects four times, alternating a killed connection and
a normally stopped connection. Before the fix, `connection_pids` grew from 1
to 5 and retained every dead connection pid. After the fix, the count is 1
after the same reconnects and at quiescence: only the live connection.

The set now forgets a connection pid when its `EXIT` arrives. A normal exit
also clears the current connection. For an application-owned external
connection, which has no link `EXIT`, the `DOWN` path forgets the pid. A
measured external connection goes from `connected: true` and one pid to
`connected: false` and zero pids, with the holder's monitor count dropping
from 1 to 0.

The close workload runs a suspend/resume cycle and an abandoned wait, stops
the worker, then calls `Client.stop/1`.

| Measurement | Before worker stop | After worker stop | After client close |
| --- | ---: | ---: | ---: |
| NATS subscriptions | 2 | 0 | n/a |
| Worker subscriptions | 1 | 0 | n/a |
| Inbox subscriptions | 1 | 0 | n/a |
| Queued subscriber messages | 0 | 0 | n/a |
| Engine listener addresses | 1 | 1 | 1 |
| Direct test children | 3 | 2 | 1 |
| Worker alive | yes | no | no |
| Client holder alive | yes | yes | no |
| Registered names | 0 | 0 | 0 |

The remaining direct child after client close is the fake engine. Stopping
that external test double returns direct children to zero. The engine listener
address is fake durable state, not a process resource, so client close does
not erase it.

## Live engine

The live test runs the same parent/child workload against the real engine
with a unique worker group. A warm-up cycle establishes the transport. The
counts are identical at start, N = 4, and 2N = 8.

| Measurement | Start | N = 4 | 2N = 8 |
| --- | ---: | ---: | ---: |
| Worker monitors, pending, running, held, task children | 0 | 0 | 0 |
| Retry table entries | 0 | 0 | 0 |
| Suspension table entries | 0 | 0 | 0 |
| Operational event queue entries | 0 | 0 | 0 |
| Readiness probe timer | 1 | 1 | 1 |
| Resubscribe timer | 0 | 0 | 0 |
| Worker links / monitors | 1 / 2 | 1 / 2 | 1 / 2 |
| Process-owner links / monitors | 1 / 1 | 1 / 1 | 1 / 1 |
| Task-supervisor links / monitors | 1 / 0 | 1 / 0 | 1 / 0 |
| Worker connection monitor | 1 | 1 | 1 |
| Worker holder monitor | 1 | 1 | 1 |
| ETS tables owned by worker | 1 | 1 | 1 |
| Gnat receivers | 2 | 2 | 2 |
| Gnat request receivers | 0 | 0 | 0 |
| Gnat ping timers | 1 | 1 | 1 |
| Lazy connection pids | 1 | 1 | 1 |
| Holder links / monitors | 2 / 1 | 2 / 1 | 2 / 1 |
| Direct test children | 2 | 2 | 2 |
| Registered names | 0 | 0 | 0 |

The two Gnat receivers are the internal request-inbox subscription and the
worker delivery subscription. No operational-event observer is configured in
this live test, so the worker owns only the retry ETS table.

## Bounds and deliberately retained state

- The suspension table holds at most 1,024 entries and evicts the oldest entry
  beyond that cap. The dispatcher queue also holds at most 1,024 events. The
  finished workload leaves both at zero.
  `test_suspension_tracker_is_bounded` and
  `test_default_queue_capacity_is_1024` cover the caps.
- Retry bookkeeping holds at most one entry per task with an unresolved
  application failure. Success, final rejection, acquisition loss, and worker
  stop remove entries, and a replacement worker starts empty. The table is
  not capacity-capped; the fixed successful workload leaves it at zero.
  `retry bookkeeping is released when the worker stops` measures one entry
  before stop and an absent ETS table after stop.
- Worker `held`, `monitors`, and `pending` entries exist only for deliveries
  currently known to that worker. Stop clears the pending queue and the
  process that owns the held set. They are zero after quiescence.
- The readiness probe timer is deliberately retained while a worker has a
  known request transport. It is one per worker and is cancelled on stop. The
  resubscribe timer exists only while delivery is down.
- `connection_pids` is bounded by live connections after the reconnect fix.
  An owned connection is removed on `EXIT`; an external connection is removed
  on `DOWN`.
- The engine listener address for an abandoned wait remains until the promise
  settles. The stable inbox address bounds repeated waits for one pending run
  to one engine registration.
- The fake engine's promises, tasks, and listener addresses represent durable
  engine state, not SDK process state. They are not cleared by client close.
- The worker's process owner and task supervisor live for the worker's
  lifetime. Stop now reaps both before returning.

## Rules and tests

| Rule | Test |
| --- | --- |
| Finished suspend/resume cycles leave identical SDK counters at N and 2N | `fixed suspend and resume workload reaches a per-process plateau at N and 2N` |
| Abandoned waits leave no caller subscription, task, timer, or listener after settlement | `abandoned result waits release caller resources and listener addresses at settlement` |
| A cancelled caller releases its local resources while the run stays pending | `a caller cancelled during a result wait releases its local resources` |
| A drained worker stop reaps the worker, process owner, task supervisor, timers, and subscriptions | `a drained worker stop leaves no worker process, timer, subscription, or listener` |
| A half-processed delivery stops cleanly and a replacement starts with fresh worker processes | `a worker stop during a half-processed delivery leaves no worker resources and a replacement starts clean` |
| Client close after worker stop leaves no SDK process | `client close after the workloads leaves no SDK process` |
| Reconnects retain only the live connection pid | `a reconnecting lazy connection retains only live connection pids` |
| An external connection pid is forgotten on `DOWN` | `an external connection pid is forgotten when its connection exits` |
| Worker stop releases retry bookkeeping | `retry bookkeeping is released when the worker stops` |
| Waiting for the worker to exit stays within the stop timeout | `a stop that replies but never exits still returns within its budget` |
| Handler tasks finish exiting before the owner reports shutdown | `owner shutdown returns only after its handler tasks have exited` |
| Repeated waits for one pending run use one listener address | `one thousand waits reuse one listener and leave no local subscriptions` |
| The suspension tracker is capped at 1,024 entries | `test_suspension_tracker_is_bounded` |
| The event queue and suspension capacities are 1,024 | `test_default_queue_capacity_is_1024` |
| Live N and 2N workloads return every SDK counter to its starting value | `live suspend and resume returns SDK resource counts to their start` |

## How to rerun

From `sdks/elixir/durable_nats_sdk`:

```sh
mise exec -- mix test test/durable_nats/resource_bounds_test.exs
```

Set `DURABLE_RESOURCE_BOUNDS_MEASURE=1` to skip fixture comparisons and print
the `MEASURED` snapshots used to update the fixture after an intentional
change.

The live test needs the engine binary and a container runtime. Set
`DURABLE_NATS_E2E_BINARY` to the binary and run:

```sh
DURABLE_NATS_LIVE_REQUIRED=1 \
  mise exec -- mix test --include e2e test/e2e/resource_bounds_e2e_test.exs
```

## What is not proven

- Process heap size, allocator retention, native buffers, and broker disk use
  are not measured. The counters describe SDK-owned processes and entries.
- Application-created timers are not counted. Only SDK-owned timers and the
  Gnat ping timer are part of the inventory.
- Engine-side listener retention is measured against the in-process fake.
  The live test does not read engine listener internals; the
  [engine guide](../../../docs/resource-bounds.md) covers engine state.
- Worker stop is measured for a drained stop. A finite deadline that expires
  with user code still running returns an unknown outcome and cannot make
  that handler disappear.
- Reconnects use an in-process connection stand-in. A live broker restart
  storm, clustered brokers, remote accounts, and multiple engines are not
  exercised.
- The live workload is a small fixed suspend/resume cycle. It is not a load
  test and does not measure broker or engine throughput.
