# Outage traffic and caller waits

This guide records what the Elixir SDK does when the engine or one transport
is unavailable. The measurements come from
`test/durable_nats/outage_traffic_test.exs`. Timer-driven cases use injected
timer messages and a 1 second task TTL so a window can be measured without
waiting through the production defaults.

A transport failure is not an application failure. It does not spend the
function retry budget. A failed settle is not retried by the worker; the task
is left for lease expiry and redelivery. A failed step or suspend releases the
task without charging the function retry budget.

## Request transport down, delivery up, worker idle

The worker runs a read-only `promise.get` probe at the heartbeat cadence. It
does not subscribe again while delivery is healthy, and it sends no task
heartbeat while idle.

| Measurement | Before | After |
| --- | --- | --- |
| Probe requests in six scheduled windows | 6 | 6 |
| Probe spacing | 1,000 ms every time | 1,000 to 2,000 ms with jitter |
| Measured probe spacing across three seeds | 1,000 ms | 1,125 to 1,949 ms |
| Probe requests per minute, normalized to the scheduled windows | 60 | 38.1 to 42.2 |
| Resubscribe attempts | 0 | 0 |
| Task heartbeats | 0 | 0 |

The upper bound remains one probe per heartbeat interval per worker. The
default interval is 15 seconds, so the default upper bound is four probes per
minute. Jitter spreads workers that observed the same outage.

## Request transport down with tasks in flight

The in-flight measurement uses a gated handler. It records requests after the
transport goes down, then finishes the handler with either a normal return or
a `Context.run/3` step.

| Measurement | N = 1, settle | N = 1, step | N = 20, mixed |
| --- | --- | --- | --- |
| Window with 1 second TTL | 1.1 s | 1.1 s | 2.2 s |
| Heartbeats per task | 1 | 1 | 2 |
| Heartbeat spacing | No second sample | No second sample | 1,001 to 1,004 ms |
| `task.fulfill` | 1 | 0 | 10 |
| `task.fence` | 0 | 1 | 10 |
| `task.release` | 0 | 0 | 10 |
| Retries of any one write | 0 | 0 | 0 |

A task emits at most one heartbeat per heartbeat interval while its handler
is alive. A normal handler return causes one `task.fulfill`. A failed step
causes one `task.fence` followed by one `task.release`. There is no per-call
retry loop around those writes. Total write traffic in a fixed window is
therefore bounded by the number of admitted tasks, not by the number of
failed requests.

Heartbeat spacing was already bounded and remains unchanged. It has no
jitter. Adding jitter without shortening the lease would require an owner
decision because the current interval is half the task TTL.

## Delivery down, request transport up

The connection process is killed and the replacement subscribe calls fail.
The first resubscribe is immediate. Later attempts use exponential spacing.

| Measurement | Before | After |
| --- | --- | --- |
| Attempt delays 1 to 6 | 250, 500, 1,000, 2,000, 4,000, 4,000 ms | Same ranges with jitter |
| Jittered ranges | None | [250, 500), [500, 1,000), [1,000, 2,000), [2,000, 4,000), 4,000, 4,000 ms |
| Measured delays across three seeds | Not applicable | 310 to 437, 541 to 869, 1,419 to 1,747, 2,122 to 3,242, 4,000, 4,000 ms |
| Request-transport calls | 0 | 0 |
| Successful recovery | One subscribe | One subscribe |

The configured constant is 5,000 ms, but the current exponent cap makes the
effective ceiling 4,000 ms. This change preserves that measured behavior. The
owner decision is whether 4,000 ms is the intended production ceiling.

## Logs during an outage

The log check counts lines by level and message with `ExUnit.CaptureLog`.

| Request outage with 20 tasks in 2.2 s | Before | After |
| --- | --- | --- |
| Start line | 1 | 1 |
| `heartbeat failed` warnings | 40 | 0 |
| `task.fulfill failed` errors | 10 | 0 |
| `task.release failed` warnings | 10 | 0 |
| `transient failure` errors | 10 | 0 |
| Periodic summary lines | 0 | 1 to 2 |
| Recovery line | 1 | 1 |
| Total outage lines | 71 | 3 to 4 |

The start line is the existing readiness transition, for example:

```text
worker: readiness=degraded transport=request reason=timeout
```

While the condition persists, the worker emits at most one summary per probe
window:

```text
worker: request transport still unavailable failures_since_last_summary=21 reason=status_503
```

The count includes request-transport failures observed by the worker since
the previous summary, or since the last successful request if one intervened.

The reason is the most recent failure in that same window. A summary is
emitted only when the transport was already down and the count is greater
than zero. A successful probe emits no summary and clears the count.

The reason field uses a fixed vocabulary:

| Reason | Meaning |
| --- | --- |
| `timeout` | A local request deadline or transport timeout expired. |
| `connection_refused` | The transport refused the connection. |
| `status_503` | The engine or NATS returned status 503. |
| `other` | Any other failure, including a failure with no classified reason. |

Only that vocabulary is interpolated into the reason field. Raw errors,
payload data, promise ids, task ids, URLs, and inspected terms never appear in
it.

Recovery uses the existing
`worker: readiness=healthy` line. If delivery is still down, request recovery
uses `worker: request transport restored`. The extra line is needed in that
state because readiness remains degraded on the delivery transport. When
delivery is up, the readiness line already reports the recovery, so the
request-specific line is omitted. It is emitted only on the down-to-up request
transition, not on every successful request.

Delivery recovery emits `worker: delivery subscription restored` followed by
the readiness line. Failed subscribe attempts do not log one line per
attempt.

Application errors, malformed requests, lease conflicts, and unrecognized
engine replies still log at their original level. They are not transport
outage noise.

A heartbeat exception or throw is a defect in the worker process, not an
outage. It logs `worker: heartbeat crashed` at warning level and does not
change request readiness or the outage failure count.

## A caller waiting for a result

`DurableNats.Handle.result/2` races a push listener against polling. The
caller-supplied timeout is measured from the start of the wait. The wait does
not settle or cancel the durable run.

With the request transport down, a 150 ms wait returned at the deadline with
the first poll error, `{:error, {:request_timeout, 50, "promise.get"}}` in the
test transport. If no poll error arrives before the deadline, the caller sees
`{:error, :timeout}`. The simulated run remained pending and resolved when a
later wait was made with the transport restored.

Local resources return to baseline:

| Resource after the wait | Measured result |
| --- | --- |
| Direct child processes | Baseline |
| Maximum direct-child growth across 1,000 waits | 0 |
| NATS subscriptions | Baseline |
| Monitors held by the test connection | Baseline |

The unbounded resource was the engine listener address, not a local process.
Each wait used a random inbox, so 1,000 waits registered 1,000 distinct
addresses. The inbox is now stable for one client and promise, and the engine
deduplicates the registration:

| Waits against one pending run | Distinct listener addresses before | After |
| --- | --- | --- |
| 1,000 concurrent waits | 1,000 | 1 |

The engine keeps that listener until the promise settles because the wire
protocol has no unregister operation. The stable address bounds repeated
waits for the same pending run. A caller that needs no retained listener must
use polling without the listener path, which is not a separate public API in
this SDK revision.

See [resource bounds](resource-bounds.md) for the N and 2N abandoned-wait
measurements, the SDK resources released when a wait ends, and the cleanup
contract for worker stop and client close.

## Recovery

The unit recovery check starts with a gated task, takes both transports down,
fails its settlement, restores both transports, and redelivers the task. The
same worker process recovers without a restart. The recovery window contains
one successful subscribe, one probe, one journal read, one acquire, and one
successful fulfill. It contains no release and no burst of queued writes.
The first handler invocation is followed by one redelivery invocation, and
only the redelivery settles the task.

The live test stops and restarts a real engine process. It covers an idle
worker and a handler held in flight across the restart. The worker keeps the
same PID, returns to healthy, and the held task resolves once with one handler
invocation after the engine returns.

## What is not covered

- A fleet of workers starting at the same instant is not load-tested. Jitter
  is checked per worker, not as a fleet-wide arrival distribution.
- Delivery-down tests use the SDK stand-in. The live test covers an engine
  process restart while the broker stays up.
- Engine-side listener retention is inferred from the register protocol and
  the deduplication behavior, not read from engine internals.
- HTTP 4xx responses, malformed replies, and lease conflicts remain
  per-request decisions and are not folded into outage summaries.
- Load-balancer behavior and multi-instance engine recovery are outside this
  measurement.

## Owner decisions

- Whether the effective 4,000 ms resubscribe ceiling should stay as measured
  or become the configured 5,000 ms.
- Whether heartbeat should gain jitter. Any future jitter must preserve lease
  renewal within the TTL.
- Whether probe jitter from one to two heartbeat intervals is the desired
  fleet-wide spreading policy, and whether one summary per probe window is the
  desired log cadence.
- Whether returning the first transport error at a result deadline is the
  desired caller contract, or whether every expired wait should return
  `{:error, :timeout}`.
- Whether one engine listener per pending client and promise is acceptable.
  Removing it immediately would require a wire-level unregister operation.
