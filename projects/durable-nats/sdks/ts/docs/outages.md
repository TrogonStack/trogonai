# Outage traffic and caller waits

This guide records what the TypeScript SDK sends and logs when the engine or
one transport is unavailable. The measurements come from
`test/outageTraffic.test.ts` and `test/outageLive.test.ts`. The offline tests
use an in-process network with independent request and delivery failures,
fake timers, a 1 second task TTL, and three random seeds for each jittered
path. The live test stops the engine process while the broker and delivery
subscription stay up.

A transport failure is not an application failure. It does not spend the
function retry budget. A failed settle is not retried by the worker; the task
is left for lease expiry and redelivery. A failed step or suspend releases the
task without charging the function retry budget.

## Request transport down, delivery up, worker idle

The worker runs a read-only `promise.get` probe. It does not subscribe again
while delivery is healthy, and it sends no task heartbeat while idle. During a
request outage, probe eligibility is jittered from one to two heartbeat
intervals.

| Measurement | Before | After |
| --- | --- | --- |
| Probes in 40 s of fake time | 40 at the fixed 1 s test cadence | 26 to 27 |
| Probe spacing | 1,000 to 1,003 ms over 6 s | 1,010 to 1,964 ms across three seeds |
| Start lines | 0 | 1 warning |
| Recovery summary lines | 0 | 1 info |
| Probe timers after the window | 1 | 1 |

The production cadence is `max(1_000, floor(ttl / 2))`, which defaults to 15
seconds. The jittered delay is uniform from 15 to 30 seconds, so the upper
bound stays four probes per minute per worker and workers that observed the
same outage do not probe in lockstep. The test cadence is 1 second because the
measurements use a 1 second TTL.

## Request transport down with tasks in flight

The in-flight measurements use gated handlers. One case settles one task, one
runs a local step, and one mixes ten of each.

| Measurement | N = 1, settle | N = 1, step | N = 20, mixed |
| --- | --- | --- | --- |
| Window | 1.1 s | 1.1 s | 2.2 s |
| Heartbeats per task | 1 | 1 | 2 |
| Heartbeat spacing | No second sample | No second sample | 1,000 ms |
| `task.fulfill` | 1 | 0 | 10 |
| `promise.settle` | 0 | 1 | 10 |
| `task.release` | 1 | 1 | 20 |
| Retries of any one write | 0 | 0 | 0 |
| Function retry attempts charged | 0 | 0 | 0 |

These request counts are the same before and after. A normal handler return
causes one `task.fulfill`. A failed step or suspend releases the task once.
There is no per-call retry loop around those writes. Total write traffic in a
fixed window is bounded by the number of admitted tasks, not by the number of
failed requests.

Heartbeat spacing is deliberately unchanged. It has no jitter because the
interval is half the task TTL and adding jitter could let a lease expire.

The log counts change:

| Request outage logs | Before | After |
| --- | --- | --- |
| Start line | 0 | 1 warning |
| Per-failure errors, N = 1 settle | 1 | 0 |
| Per-failure errors, N = 1 step | 1 | 0 |
| Per-failure errors, N = 20 mixed | 20 | 0 |
| Debug detail, N = 20 mixed | 0 | 20 |
| Recovery summary | 0 | 1 info |

Per-failure detail remains at debug level. The start line is emitted once.

## Delivery down, request transport up

The SDK-owned connection closes and replacement subscribe calls fail. The
first retry uses a jittered delay. Later retries use an exponentially growing
ceiling with jitter between half and all of that ceiling.

| Measurement | Before | After |
| --- | --- | --- |
| Window | 30 s | 30 s |
| Subscribe attempts | 9 | 10 to 11 across three seeds |
| Attempt spacing | 250, 500, 1,000, 2,000, 4,000, then 5,000 ms | 436 to 4,667 ms across three seeds |
| Request-transport calls | 0 | 0 |
| Start line | 0 | 1 warning |
| Per-attempt info lines | 0 | 0 |
| Recovery summary | 0 | 1 info |
| Successful recovery | One subscribe | One subscribe |

The defaults are a 250 ms base and a 5,000 ms ceiling. The ceiling doubles per
failed attempt up to 5,000 ms. At the ceiling the delay is uniform from 2,500
to 5,000 ms, so steady-state attempts are at most 24 per minute per worker.
The ramp reaches that ceiling after six failed attempts. One timer is
outstanding. Every attempt yields to that timer even when the connection
rejects immediately.

## Both transports down

An in-flight task keeps its lease heartbeat while delivery is lost. The
heartbeat observes the request outage, and failed subscribes observe the
delivery outage. Each transport gets one start line. Per-failure detail stays
at debug. Restoring both transports produces one summary per transport and
the same worker serves new work without a restart.

| Measurement | Before | After |
| --- | --- | --- |
| Request start lines | 0 | 1 |
| Delivery start lines | 0 | 1 |
| Per-attempt subscribe info lines | 0 | 0 |
| Request recovery summaries | 0 | 1 |
| Delivery recovery summaries | 0 | 1 |
| New work on the same worker | Yes | Yes |

## Logs during an outage

The request start line names the transport, the bounded operation, the
bounded reason, and the next action:

```text
worker: request transport unavailable operation=task.heartbeat reason=timeout next=keep lease renewal on the TTL cadence
```

An idle worker uses `next=probe with bounded jitter`. The delivery start line
has the same shape:

```text
worker: delivery transport unavailable operation=connect reason=disconnected next=resubscribe with bounded backoff
```

Recovery emits one summary with the duration and failed requests by
operation. Counts reset for the next outage:

```text
worker: request transport restored duration_ms=6000 failures=promise.get:6,task.fulfill:10,task.heartbeat:40,task.release:20
worker: delivery transport restored duration_ms=30000 failures=subscribe:10
```

The operation vocabulary is the set of wire operations the worker can send
plus `other`, so the failure map cannot grow with traffic. Reasons use this
fixed vocabulary:

| Reason | Meaning |
| --- | --- |
| `timeout` | A local request deadline or transport timeout expired. |
| `connection_refused` | The transport refused the connection. |
| `connection_error` | Another connection failure occurred. |
| `disconnected` | The delivery connection reported disconnected. |
| `status_503` | The engine returned status 503. |
| `status_5xx` | The engine returned another server fault. |
| `other` | Any other failure. |

Only that vocabulary is interpolated into the reason field. Raw errors,
payload data, promise ids, task ids, URLs, and credentials never appear in it.
Application errors, malformed requests, lease conflicts, and unrecognized
engine replies keep their original log level. They are not transport outage
noise and do not start an outage summary.

There is no periodic summary. The start line is emitted once per outage and
the recovery line once per recovery.

## A caller waiting for a result

`Handle.result({ timeoutMs })` applies one deadline to the whole wait, across
listener registration and every poll. The default is 60 seconds. Transport
failures during the wait are remembered but do not end it early. When the
deadline expires, `ResultWaitTimeoutError` is raised. It carries `promiseId`,
`timeoutMs`, and the first transport error, if any. The durable run is not
settled, cancelled, released, or retried.

| Measurement | Before | After |
| --- | --- | --- |
| API | `result({ timeoutMs: 250 })` | Same |
| Request transport down | First `NetworkError` after about 1 ms | `ResultWaitTimeoutError` at 250 ms |
| Run state after the wait | Pending | Pending |
| Requests during the wait | `promise.get`, `promise.register_listener` | Same |
| Active subscriptions after the wait | 0 | 0 |
| Pending timers after the wait | 0 | 0 |
| Later wait after recovery | Returns the value | Returns the value |

With only the notification path down, the polling backstop resolves the
result and leaves no active subscription or timer behind. A stored rejection
is raised at once rather than being converted into a timeout.

The listener address is stable for one client and promise. The engine
deduplicates listener registrations by address. `LocalNetwork` uses the same
deduplication rule.

| Waits against one pending run | Before | After |
| --- | --- | --- |
| Distinct listener addresses after 1,000 waits | 1,000 | 1 |
| Active subscriptions after the waits | 0 | 0 |
| Pending timers after the waits | 0 | 0 |

The engine keeps a listener until the promise settles because the wire
protocol has no unregister operation. A stable address bounds repeated waits
for the same pending run. Different promises and different clients use
different addresses.

## Outstanding resources

The outage does not add retained state per failed request. The worker keeps a
fixed set of failure counters keyed by the bounded operation vocabulary.

| Scenario | Delivery subscription | Timers | Tasks and waiters after the window |
| --- | --- | --- | --- |
| Request transport down, idle | 1, unchanged | 1 probe timer | 0 in flight, 0 pending heartbeats |
| Request transport down, tasks in flight | 1, unchanged | 1 probe timer | `inFlight` 0, `pendingHeartbeats` 0, `heldDeliveries` 0, `activeDeliveries` 0, `blockedDeliveries` 0, `attemptCounts` 0, `admissionWaiters` 0 |
| Delivery down | 0 while resubscribing | 1 reconnect timer, plus 1 probe timer when the request path has a result | 0 new handlers admitted |
| Both transports down | 0 while resubscribing | 1 reconnect timer and 1 probe timer | No queued writes; new work settles on the same worker after recovery |
| Caller wait | 0 local subscriptions after the wait | 0 after the wait | The durable run is untouched; one engine listener address per client and promise remains until settlement |

The twenty-task test asserts each task map is empty after settlement. The
caller wait test asserts 1,000 waits leave one listener address, no active
subscription, and no timer. The probe and reconnect tests assert the timer
count stays fixed.

## Recovery

Recovery is driven by real request and subscription successes. A successful
request ends the request outage, emits the summary, and resets its counts. A
successful subscribe does the same for delivery. The next outage starts a
fresh start line and fresh counts.

The worker process is not restarted. The live test stops the engine process,
keeps the delivery subscription, restores the engine, and completes a new
workflow on the same worker.

## Rules and tests

| Rule | Test |
| --- | --- |
| Idle probes are bounded and jittered, start once, summarize once, and reset counts | `request outage probes are bounded and jittered` |
| A settling task writes once and spends no retry budget | `request outage with one settling task writes once and spends no retry` |
| A stepping task writes once and spends no retry budget | `request outage with one stepping task writes once and spends no retry` |
| Twenty mixed tasks keep bounded writes, heartbeats, and retained state | `request outage with twenty mixed tasks stays bounded` |
| Resubscribe attempts are bounded, jittered, and logged once | `delivery resubscribe is bounded, jittered, and logged once` |
| Both transports recover and the worker serves new work | `both transports down produce one start line each and recover on the same worker` |
| A stale reconnect does not summarize delivery recovery | `does not summarize delivery recovery on a stale reconnect` |
| Immediate reconnect failures yield to a real timer | `an immediately failing reconnect loop yields to a timer` |
| Operation and reason vocabularies are bounded | `outage operation and reason vocabularies are bounded` |
| Failure reasons use the fixed vocabulary | `failure reasons use a fixed vocabulary and never include raw errors` |
| Starting a worker resets outage state | `start resets outage state` |
| A caller deadline leaves the run and local resources untouched | `uses one deadline across transport failures and leaves the run pending` |
| A zero deadline leaves the run pending | `a zero deadline leaves the run pending` |
| Notification-path failure falls back to polling | `falls back to polling when only the notification path is down` |
| A notification failure is remembered at the deadline | `remembers a notification path failure when the deadline expires` |
| A listener registration failure is remembered at the deadline | `remembers a listener registration failure when the deadline expires` |
| A stored rejection is raised before the deadline | `raises a stored rejection before the deadline` |
| Repeated waits reuse one listener and leave no residue | `reuses one listener address per client and promise and leaves no residue` |
| Invalid caller deadlines are rejected | `rejects an invalid caller deadline` |
| A real engine restart is bounded and recovers | `bounds probes and logs, summarizes recovery, and serves new work` |

## What is not covered

- A fleet of workers starting at the same instant is not load-tested. Jitter
  is checked per worker, not as a fleet-wide arrival distribution.
- The delivery-down tests use an SDK stand-in. The live test stops the engine
  process while the broker stays up.
- Engine-side listener retention is inferred from the register protocol and
  its deduplication rule, not read from engine internals.
- HTTP 4xx responses, malformed replies, and lease conflicts remain
  per-request decisions and are not folded into outage summaries.
- Load-balancer behavior and multi-instance engine recovery are outside this
  measurement.
- The live test measures an idle worker and one in-flight probe. It does not
  load-test a worker with a full task queue during an engine restart.

## Owner decisions

- `ResultWaitTimeoutError` is a new public export. `Handle.result` keeps its
  existing `timeoutMs` option and 60 second default, but a transport failure
  no longer ends a bounded wait early.
- Probe eligibility is jittered from one to two heartbeat intervals. One
  start line and one recovery summary are emitted, with no periodic summary.
- Reconnect uses a 250 ms base, a 5,000 ms ceiling, and jitter between half
  and all of the current ceiling. At the ceiling this permits 24 attempts per
  minute per worker, compared with 12 per minute without jitter.
- Heartbeats keep their lease-tied cadence and have no jitter.
- One listener address per client and promise is retained by the engine
  until settlement. Removing it immediately would require a wire-level
  unregister operation.
