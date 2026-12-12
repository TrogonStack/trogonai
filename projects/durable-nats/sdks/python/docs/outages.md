# Outage traffic and caller waits

This guide records what the Python SDK sends and logs when the engine or one
transport is unavailable. The measurements come from
`tests/test_outage_traffic.py` and `tests/test_outage_live.py`. The offline
tests use an in-process network with independent request and delivery
failures, short monkeypatched cadences, and three random seeds for each
jittered path. The live test stops the engine HTTP listener while the broker
and delivery subscription stay up.

A transport failure is not an application failure. It does not spend the
function retry budget. A failed settle is not retried by the worker; the task
is left for lease expiry and redelivery. A failed step or suspend releases the
task without charging the function retry budget.

## Request transport down, delivery up, worker idle

Python readiness probes run only inside `readiness()` calls. There is no
background probe loop. A supervisor that polls readiness therefore drives the
only idle request traffic. The probe window is jittered from one to two
heartbeat intervals.

| Measurement | Before | After |
| --- | --- | --- |
| Probes in eight readiness calls at the base interval | 7 | 3 |
| Probe spacing | 50 ms every time | 102 to 104 ms across three seeds |
| Production minimum spacing | 15 s | 15 s |
| Production probe-rate bound per worker | 4/min | 2 to 4/min |
| Resubscribe attempts | 0 | 0 |
| Task heartbeats | 0 | 0 |

The default base interval is 15 seconds. Eligibility is jittered uniformly
from 15 to 30 seconds, so a worker never probes more often than once per 15
seconds and a fleet that polls at the same instant does not probe in lockstep.

## Request transport down with tasks in flight

The in-flight measurements use gated handlers and a 100 ms task TTL. The
window is 350 ms. One case settles one task, one runs a local step, and one
mixes ten of each.

| Measurement | N = 1, settle | N = 1, step | N = 20, mixed |
| --- | --- | --- | --- |
| Heartbeats per task | 6 | 6 | 6 |
| Heartbeat spacing | 50 to 52 ms | 50 to 52 ms | 50 to 52 ms |
| `task.fulfill` | 1 | 0 | 10 |
| `task.release` | 1 | 1 | 20 |
| `promise.settle` | 0 | 2 | 20 |
| Retries of any one write | 0 | 0 | 0 |

These request counts are the same before and after. A normal handler return
causes one `task.fulfill`. A failed fulfill releases once. A local step whose
writes fail is released once without charging the retry budget. There is no
per-call retry loop around those writes. Total write traffic in a fixed window
is bounded by the number of admitted tasks, not by the number of failed
requests.

Heartbeat spacing is deliberately unchanged. It has no jitter because the
interval is half the task TTL and adding jitter could let a lease expire.

## Delivery down, request transport up

The subscription is closed and replacement subscribes fail. The first retry
uses the base delay. Later retries use an exponentially growing ceiling with
jitter between half and all of that ceiling.

| Measurement | Before | After |
| --- | --- | --- |
| Window | 0.45 s | 0.55 s |
| Subscribe attempts | 7 | 4 |
| Attempt spacing | 51 ms every time | 55 to 186 ms across three seeds |
| Request-transport calls | 0 | 0 |
| Subscribe log lines | 7 info | 0 info, debug detail only |
| Start line | 0 | 1 warning |
| Recovery summary | 0 | 1 info |
| Successful recovery | One subscribe | One subscribe |

The defaults are a 100 ms base delay and a 5,000 ms ceiling. The ceiling
doubles per failed attempt up to 5,000 ms. At the ceiling the delay is
uniform from 2,500 to 5,000 ms, so steady-state attempts are at most 24 per
minute per worker. The ramp reaches that ceiling after six failed attempts.
No attempt is made while the connection reports disconnected; the loop waits
for a usable delivery state.

## Both transports down

An in-flight task keeps its lease heartbeat running while delivery is lost.
The heartbeat observes the request outage, and failed subscribes observe the
delivery outage. Each transport gets one start line. Per-failure detail stays
at debug. Restoring both transports produces one summary per transport and
the same worker serves new work without a restart.

| Measurement | Before | After |
| --- | --- | --- |
| Request start lines | 0 | 1 |
| Delivery start lines | 0 | 1 |
| Per-attempt subscribe info lines | Many | 0 |
| Request recovery summaries | 0 | 1 |
| Delivery recovery summaries | 0 | 1 |
| New work on the same worker | Yes | Yes |

## Logs during an outage

The 20-task request outage produces these worker log counts.

| Request outage with 20 tasks | Before | After |
| --- | --- | --- |
| Start line | 0 | 1 warning |
| `heartbeat failed` warnings | 120 | 0 |
| Other per-failure warnings | 40 | 0 |
| Debug detail lines | 0 | 160 |
| Error lines | 0 | 0 |
| Recovery summary | 0 | 1 info |

The request start line names the transport, the bounded operation, the
bounded reason, and the next action:

```text
worker: request transport unavailable operation=task.heartbeat reason=timeout next=keep lease renewal on the TTL cadence
```

The delivery start line has the same shape:

```text
worker: delivery transport unavailable operation=subscribe reason=disconnected next=resubscribe with bounded backoff
```

Recovery emits one summary with the duration and failed requests by
operation. Counts reset for the next outage:

```text
worker: request transport restored duration_ms=2000 failures=promise.settle:20,task.fulfill:10,task.heartbeat:120,task.release:20
worker: delivery transport restored duration_ms=2000 failures=subscribe:4
```

Operation names are limited to the wire operations the SDK can send plus
`other`, so the failure map cannot grow with traffic. Reasons use this fixed
vocabulary:

| Reason | Meaning |
| --- | --- |
| `timeout` | A local request deadline or transport timeout expired. |
| `connection_refused` | The transport refused the connection. |
| `connection_error` | Another connection failure occurred. |
| `disconnected` | The delivery connection reported disconnected. |
| `subscription_ended` | The delivery subscription ended. |
| `status_503` | The engine returned status 503. |
| `status_5xx` | The engine returned another server fault. |
| `malformed_reply` | A reply could not be parsed. |
| `other` | Any other failure. |

Only that vocabulary is interpolated into the reason field. Raw errors,
payload data, promise ids, task ids, URLs, and credentials never appear in
it. Application errors, malformed requests, lease conflicts, and
unrecognized engine replies keep their original log level. They are not
transport outage noise.

## A caller waiting for a result

`Handle.result(timeout=...)` applies one deadline to the whole wait, across
push registration and every poll. `None` keeps the previous unbounded wait.
When the deadline expires, `ResultWaitTimeoutError` is raised. It carries
`promise_id`, `timeout`, and the first transport error, if any. The durable
run is not settled, cancelled, or released.

| Measurement | Before | After |
| --- | --- | --- |
| API | No deadline | `result(timeout=0.25)` |
| Request transport down | First `TimeoutError` after about 1 ms | `ResultWaitTimeoutError` at 250 ms |
| Run state after the wait | Pending | Pending |
| Requests during the wait | `promise.get`, `promise.register_listener` | Same |
| Active subscriptions after the wait | 0 | 0 |
| Pending task growth | 0 | 0 |
| Later wait after recovery | Returns the value | Returns the value |

With only the notification path down, the polling backstop resolves the
result and leaves no active subscription or task behind.

The listener address is stable for one client and promise. The engine
deduplicates listener registrations by address. The in-process network uses
the same deduplication rule.

| Waits against one pending run | Before | After |
| --- | --- | --- |
| Distinct listener addresses after 1,000 waits | 1,000 | 1 |
| Maximum pending task growth across 1,000 waits | 0 | 0 |
| Active subscriptions after the waits | 0 | 0 |

The engine keeps a listener until the promise settles because the wire
protocol has no unregister operation. A stable address bounds repeated waits
for the same pending run. Different promises and different clients use
different addresses.

## Recovery

Recovery is driven by real request and subscription successes. A successful
request ends the request outage, emits the summary, and resets its counts. A
successful subscribe does the same for delivery. The next outage starts a
fresh start line and fresh counts.

The worker process is not restarted. The live test stops the engine process,
keeps the delivery subscription, restores the engine, and completes a new
workflow on the same worker.

Three live runs with a 200 ms base probe interval measured:

| Live engine restart | Run 1 | Run 2 | Run 3 |
| --- | --- | --- | --- |
| Probes in the 2.5 s outage window | 8 | 7 | 8 |
| Probe spacing | 306 to 417 ms | 308 to 411 ms | 206 to 431 ms |
| Request start lines | 1 | 1 | 1 |
| Recovery summaries | 1 | 1 | 1 |
| New workflow on the same worker | Yes | Yes | Yes |

## Rules and tests

| Rule | Test |
| --- | --- |
| Idle probes are bounded and jittered | `test_request_outage_probes_are_bounded_and_jittered` |
| Probe jitter spans its bounds across seeds | `test_probe_jitter_spans_its_bounds_across_seeds` |
| A successful probe marks the request transport available | `test_successful_probe_marks_request_transport_available` |
| A success with no outage emits no recovery summary | `test_success_without_outage_does_not_log_recovery` |
| One request start line and one recovery summary, counts reset | `test_request_outage_start_summary_and_reset` |
| Operation and reason vocabularies are bounded | `test_outage_operation_and_reason_vocabularies_are_bounded` |
| Failure reasons use the fixed vocabulary | `test_failure_reason_vocabulary` |
| Start lines use the fixed next-action vocabulary | `test_next_request_action_vocabulary` |
| Startup disconnects do not log a delivery outage | `test_startup_disconnect_does_not_log_delivery_outage` |
| Connection callbacks recover a delivery outage | `test_delivery_outage_recovers_on_connection_callback` |
| Acquire transport failures stay at debug | `test_acquire_transport_failure_is_debug_only` |
| Journal read transport failures stay at debug | `test_promise_get_transport_failure_is_debug_only` |
| Unhandled transport failures stay at debug | `test_unhandled_transport_failure_is_debug_only` |
| A settling task writes once and spends no retry budget | `test_inflight_request_outage_settle` |
| A stepping task writes once and spends no retry budget | `test_inflight_request_outage_step` |
| Twenty mixed tasks keep bounded writes and heartbeats | `test_inflight_request_outage_twenty_mixed` |
| Resubscribe attempts are bounded, jittered, and logged once | `test_delivery_outage_backoff_is_bounded_and_jittered` |
| Resubscribe jitter spans its bounds across seeds | `test_resubscribe_jitter_spans_its_bounds_across_seeds` |
| Both transports recover and the worker serves new work | `test_both_transports_recover_and_worker_serves_new_work` |
| A caller deadline leaves the run and local resources untouched | `test_caller_wait_deadline_leaves_run_and_resources_untouched` |
| A zero deadline leaves the run pending | `test_caller_wait_zero_deadline_leaves_run_pending` |
| A rejection during a bounded wait is raised at once, not as a timeout | `test_bounded_wait_raises_a_rejection_before_the_deadline` |
| Notification-path failure falls back to polling | `test_caller_wait_with_notification_path_down_uses_polling` |
| A closed notification subscription falls back to polling | `test_caller_wait_with_closed_notification_subscription_uses_polling` |
| Repeated waits reuse one listener and leave no residue | `test_listener_addresses_are_stable_and_waits_leave_no_residue` |
| An unbounded wait keeps the existing error behavior | `test_caller_wait_without_deadline_keeps_existing_error_behavior` |
| Invalid deadlines are rejected | `test_result_timeout_validation` |
| A real engine restart is bounded and recovers | `test_live_request_outage_is_bounded_and_recovers` |

## What is not covered

- A fleet of workers starting at the same instant is not load-tested. Jitter
  is checked per worker, not as a fleet-wide arrival distribution.
- The delivery-down tests use the SDK stand-in. The live test stops the
  engine process while the broker stays up.
- Engine-side listener retention is inferred from the register protocol and
  its deduplication rule, not read from engine internals.
- The in-process network removes unsubscribed subscription objects. Tests
  that need a late delivery keep a reference to the subscription they captured
  while it was live.
- HTTP 4xx responses, malformed replies, and lease conflicts remain
  per-request decisions and are not folded into outage summaries.
- Load-balancer behavior and multi-instance engine recovery are outside this
  measurement.

## Owner decisions

- `Handle.result(timeout=...)` and `ResultWaitTimeoutError` are new public
  API. The default remains an unbounded wait.
- Probe eligibility is jittered from one to two heartbeat intervals. One
  start line and one recovery summary are emitted, with no periodic summary.
- Resubscribe uses a 100 ms base, a 5,000 ms ceiling, and jitter between half
  and all of the current ceiling.
- Heartbeats keep their lease-tied cadence and have no jitter.
- One listener address per client and promise is retained by the engine
  until settlement. Removing it immediately would require a wire-level
  unregister operation.

See [Resource bounds for finished runs](resource-bounds.md) for the measured
SDK-side subscriptions, tasks, timers, and worker bookkeeping after these
waits.
