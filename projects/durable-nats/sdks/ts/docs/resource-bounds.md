# Resource bounds for finished runs and stopped workers

This guide records what the TypeScript SDK retains after work finishes, after
a caller abandons a result wait, after a worker stops, and after a client or
transport closes. The measurements come from `test/resourceBounds.test.ts`
and `test/resourceBoundsLive.test.ts`, and the exact expected values are
pinned in `test/fixtures/resource-bounds/plateau.json`.

The offline measurements use `LocalNetwork`, the in-process backend. The live
measurement uses a real broker and engine through `test/helpers/liveHarness.ts`.
The counters are test-only hooks named `resourceCountsForTest()`. They count
objects, not heap bytes. Engine state and broker storage are covered by the
engine resource-bounds measurement and are not repeated here.

## Counter inventory

Each counter is read at the start of a workload, at N and 2N cycles, and after
the stated cleanup point.

| Resource | Counter |
| --- | --- |
| Reply subscriptions | `NatsNetwork.replySubscriptions` |
| Live delivery and inbox subscriptions | `NatsNetwork.subscriptions`, `LocalNetwork.subscriptions`, `LocalNetwork.subscriptionSubjects` |
| Transport status listeners and loops | `NatsNetwork.statusListeners`, `NatsNetwork.statusLoops`, `ConnectNetwork.statusListeners` |
| Registered listener addresses | `LocalNetwork.listenerAddresses`, `LocalNetwork.listenerRegistrations` |
| Callback addresses | `LocalNetwork.callbackAddresses`, `LocalNetwork.callbackRegistrations` |
| Retained backend records | `LocalNetwork.promises`, `tasks`, `schedules`, `retainedPromisePayloads` |
| Caller waits and futures | `activeLocalRuns`, `activeResultWaits`, `runningHandlers` |
| Caller timers | `resultWaitTimers`, `pollTimers`, `inspectTimers`, `httpTimers` |
| Caller listener subscriptions | `PromiseNamespace.listenerSubscriptions` |
| Worker delivery and status subscriptions | `deliverySubscriptions`, `statusSubscriptions` |
| Worker timers | `probeTimers`, `reconnectTimers`, `heartbeatLoops` |
| Worker in-flight work | `inFlight`, `pendingHeartbeats`, `heldDeliveries`, `activeDeliveries`, `admissionWaiters`, `blockedDeliveries`, `runningHandlers` |
| Worker retry and wait maps | `attemptCounts`, `suspendedWaits` |
| Worker outage maps | `requestOutageFailures`, `deliveryOutageFailures` |
| HTTP requests in flight | `httpRequests` |

## Fixed suspend and resume workload

The offline workload is a parent that calls `ctx.rpc("child", value)`, waits
for the child to settle, resumes, and settles. Four cycles run on one client,
then four more run on the same client, so the second measurement covers eight
cycles. Every SDK counter is zero at both measurement points. The local
backend's durable records grow at a fixed rate.

| Offline measurement | Start | N = 4 | 2N = 8 |
| --- | ---: | ---: | ---: |
| SDK counters in `suspendResumeSdk` | 0 | 0 | 0 |
| `LocalNetwork.promises` | 0 | 8 | 16 |
| `LocalNetwork.tasks` | 0 | 4 | 8 |
| `LocalNetwork.retainedPromisePayloads` | 0 | 8 | 16 |
| Listener addresses and registrations | 0 | 0 | 0 |
| Callback addresses and registrations | 0 | 0 | 0 |
| Subscriptions and subscription subjects | 0 | 0 | 0 |

The per-cycle delta is two promises, one task, no schedules, and two retained
promise payloads. This is the in-process model of durable state, not
process-side SDK bookkeeping. The engine measurement records the same kind of
linear state growth.

The live workload runs the same parent and child through a real worker and
engine. A warm-up cycle establishes the transport connections. The counters
below are identical before the measured cycles, at N = 4, and at 2N = 8.

| Live measurement | Before | N = 4 | 2N = 8 |
| --- | ---: | ---: | ---: |
| Client HTTP requests and timers | 0 | 0 | 0 |
| Client NATS reply subscriptions and subscriptions | 0 | 0 | 0 |
| Client NATS status listeners and loops | 1 | 1 | 1 |
| Worker delivery and status subscriptions | 1 | 1 | 1 |
| Worker probe timers | 1 | 1 | 1 |
| Worker reconnect timers | 0 | 0 | 0 |
| Worker heartbeat loops and pending heartbeats | 0 | 0 | 0 |
| Worker in-flight, held, active, and queued deliveries | 0 | 0 | 0 |
| Worker retry, wait, and outage maps | 0 | 0 | 0 |
| Worker NATS subscriptions | 1 | 1 | 1 |
| Worker NATS status listeners and loops | 1 | 1 | 1 |

The live test also stops the worker and closes the client, then checks the
zero counts in the fixture.

## Abandoned result waits

The caller abandons a wait for a pending promise either by letting its
deadline expire or by aborting it. Four waits run, then four more, and every
wait is checked before and after it ends.

| Measurement | N = 4 | 2N = 8 | After the promises settle |
| --- | ---: | ---: | ---: |
| `activeResultWaits` | 0 | 0 | 0 |
| `resultWaitTimers` | 0 | 0 | 0 |
| `pollTimers` | 0 | 0 | 0 |
| `listenerSubscriptions` | 0 | 0 | 0 |
| `LocalNetwork.listenerAddresses` | 4 | 8 | 0 |
| `LocalNetwork.listenerRegistrations` | 4 | 8 | 0 |
| `LocalNetwork.subscriptions` | 0 | 0 | 0 |

The listener address is deliberately retained by the engine side until the
promise settles. The wire protocol has no unregister operation. Each wait
leaves no caller subscription, timer, wait, or future. The address is one per
client and promise, so repeated waits for one pending run do not add more.
Settlement removes the address. The local backend measurements above show
the retained addresses disappearing at that point.

## Worker stop

A worker with one running handler and one delivery waiting for a concurrency
slot is stopped without a drain deadline. Stop unsubscribes delivery, waits
for the admitted handler, cancels the admission waiter, retires the heartbeat
and probe timers, and closes the SDK-owned transport. A replacement worker
then starts on the same network and completes a new task.

| Measurement | Before stop | After stop, before cleanup fixes | After stop, current |
| --- | ---: | ---: | ---: |
| Delivery subscriptions | 1 | 0 | 0 |
| Status subscriptions | 1 | 1 | 0 |
| Status listeners on the network | 1 | 1 | 0 |
| Probe timers | 1 | 0 | 0 |
| Reconnect timers | 0 | 0 | 0 |
| Heartbeat loops | 1 | 0 | 0 |
| In-flight entries | 1 | 0 | 0 |
| Pending heartbeats | 0 | 0 | 0 |
| Held deliveries | 2 | 0 | 0 |
| Active deliveries | 2 | 0 | 0 |
| Admission waiters | 1 | 0 | 0 |
| Running handlers | 1 | 0 | 0 |
| Request outage failure entries | 0 | 0 | 0 |

Two additional stop cases expose state that is intentionally different:

| Case | Measurement | Before cleanup fix | Current |
| --- | --- | ---: | ---: |
| Released task with a retry pending | `attemptCounts` after stop | 1 | 1 |
| Request outage while stopping | `requestOutageFailures` after stop | 1 | 0 |

`attemptCounts` is the worker's retry telemetry cache. With the run-wide
capability it mirrors the retained engine count; without the capability it is
worker-local and a replacement worker starts with zero. `retryAttempt(taskId)`
remains readable after the worker stops. This is existing public behavior and
is not cleaned up. The map holds one entry per task that has an application
failure not yet resolved or exhausted. It is cleared for that task on success
or final rejection, and a replacement worker starts empty.

The request outage map is bounded by the fixed operation vocabulary and is
reset on stop. Delivery outage state is reset by the same path.

## Client and transport close

Closing the in-process backend after listener and subscription activity
clears every backend record. Closing a local client clears the same records
through its network. Closing a Connect transport unsubscribes the status
forwarder, and closing NATS clears status listeners and waits for the status
loop to end.

| Measurement | Before close | After close, before cleanup fixes | After close, current |
| --- | ---: | ---: | ---: |
| Local backend promises | 3 | 3 | 0 |
| Local backend tasks | 1 | 1 | 0 |
| Local backend schedules | 1 | 1 | 0 |
| Local backend callback addresses | 1 | 1 | 0 |
| Local backend listener addresses | 1 | 1 | 0 |
| Local backend subscriptions | 1 | 0 | 0 |
| Local client backend promises | 2 | 2 | 0 |
| Local client backend tasks | 1 | 1 | 0 |
| Connect status listeners forwarded to NATS | 1 | 1 | 0 |
| NATS status listeners | 1 | 1 | 0 |
| NATS status loops | 1 | 1 | 0 |

## Bounds

- `suspendedWaits` holds at most 1024 entries and evicts the oldest entry
  beyond that bound. `bounds and clears the suspension tracker` covers the
  cap, eviction order, and stop cleanup.
- Request outage failures use the fixed request operation set plus `other`,
  and delivery outage failures use `connect` and `subscribe`. The maps cannot
  grow with arbitrary operation strings. `request outage with twenty mixed
  tasks stays bounded` checks that those maps are empty after normal
  settlement.
- `LocalNetwork.listeners` deduplicates addresses per awaited promise. One
  client and promise has one stable address, which bounds repeated waits for
  the same run. `reuses one listener address per client and promise and leaves
  no residue` covers the deduplication.
- With `maxConcurrency` set, retry telemetry has one entry per admitted
  failed task, so it is bounded by the concurrency limit. A replacement worker
  starts with an empty map. `bounds retry telemetry by concurrent admissions`
  fills the limit and checks the queued delivery does not add an entry.

## Rules and tests

| Rule | Test |
| --- | --- |
| Four and eight suspend/resume cycles have identical SDK counts, while backend records grow by the recorded per-cycle delta | `fixed suspend and resume workload reaches a per-process plateau` |
| An abandoned wait leaves no caller resource, and settlement removes the retained listener address | `abandoned result waits release caller resources and listener addresses at settlement` |
| Stop releases delivery, status, timer, heartbeat, admission, and in-flight resources, and a replacement starts clean | `worker stop releases in-flight and half-processed deliveries` |
| Stop keeps retry telemetry readable without retaining delivery resources | `worker stop keeps retry telemetry readable while releasing delivery resources` |
| Stop clears request and delivery outage bookkeeping | `worker stop drops outage bookkeeping` |
| Retry telemetry is bounded by concurrent admissions and resets on replacement | `bounds retry telemetry by concurrent admissions` |
| Closing a client, local network, Connect transport, or NATS transport releases the measured resources | `closing a client or network releases what it still retains` |
| Live N and 2N workloads return every SDK counter to its starting value | `returns to the starting SDK resource counts after N and 2N cycles` |
| Retry telemetry survives on the same worker and resets on a replacement | `starts a replacement worker with a fresh full budget` |
| The suspension tracker is capped and cleared on stop | `bounds and clears the suspension tracker` |
| Repeated waits for one pending run use one listener address and leave no caller residue | `reuses one listener address per client and promise and leaves no residue` |
| Normal worker settlement leaves retry, heartbeat, delivery, and admission maps empty | `request outage with twenty mixed tasks stays bounded` |

## How to rerun

From `sdks/ts`:

```sh
mise exec -- pnpm vitest run test/resourceBounds.test.ts
```

To print the measured objects, set `DURABLE_RESOURCE_BOUNDS_MEASURE=1` for
the same command.

The live test needs the engine binary and a container runtime. Build the
engine from the repository root with `mise exec -- cargo build --locked --bin
durable-nats`. The harness uses its default binary location, or set
`DURABLE_NATS_E2E_BINARY` to another copy.

```sh
DURABLE_NATS_E2E=1 DURABLE_NATS_LIVE_REQUIRED=1 \
  mise exec -- pnpm vitest run test/resourceBoundsLive.test.ts
```

Update `test/fixtures/resource-bounds/plateau.json` only after an intentional
workload or behavior change. The fixture is compared exactly, so the test
failure identifies the counter that moved.

## What is not proven

- Process heap size, allocator retention, native buffers, and broker disk use
  are not measured. The counters describe SDK-owned records and handles.
- Engine state, stream retention, consumer counts, and collector behavior are
  measured by the engine resource-bounds tests, not by this SDK suite.
- `LocalNetwork` models durable records in memory. Its `promises`, `tasks`,
  `schedules`, and payload counts are reported as retained state, not as
  process-side SDK bookkeeping.
- Abandoned waits are measured against the in-process backend. Engine-side
  listener retention is inferred from the register protocol and its
  deduplication rule, not read from engine internals.
- Worker stop is measured without a drain deadline. A deadline that expires
  while user code is still running reports an unknown outcome and cannot make
  that handler disappear.
- The live measurement uses one local broker and one engine. Clustered
  brokers, remote accounts, and multiple engines in one account are not
  exercised.
- The live workload is a small fixed suspend/resume cycle. It is not a load
  test and does not measure broker or engine throughput.
