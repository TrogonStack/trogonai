# Outage traffic and caller waits

This guide records what the Rust SDK sends and logs when the engine or one
transport is unavailable. The measurements come from
`tests/outage_traffic_test.rs` and `tests/outage_live_test.rs`, with focused
unit tests in `src/worker.rs`, `src/network.rs`, `src/retry.rs`, and
`src/local_network.rs`. The offline tests use an in-process network with
independent request and delivery failures and paused Tokio time. The jitter
helpers are exercised with three seeds.

A transport failure is not an application failure. It does not spend the
function retry budget. A failed settle is not retried by the worker outside
the bounded 503 path; the task is left for lease expiry and redelivery. A
failed step or suspend releases the task without charging the function retry
budget.

## Request transport down, delivery up, worker idle

The worker sends a read-only `promise.get` liveness probe after its first
request result. It does not subscribe again while delivery is healthy, and it
sends no task heartbeat while idle. A failed probe makes the next delay
uniform from one to two cadence intervals. A successful probe restores the
fixed cadence.

| Measurement | Before | After |
| --- | --- | --- |
| Probe requests in 10 s | 10 | 7 |
| Probe spacing | 1,000 ms every time | 1,100 to 2,000 ms |
| Start warning | 0 | 1 |
| Recovery summary | 0 | 1 |
| Resubscribe attempts | 0 | 0 |
| Task heartbeats | 0 | 0 |
| Active request futures after the window | 0 | 0 |

The cadence is `max(1_000, ttl / 2)` milliseconds, which defaults to 15
seconds. The lower bound remains one probe per cadence per worker, so the
default upper bound is four probes per minute. Jitter spreads workers that
observed the same outage. The healthy probe cadence is unchanged.

## Request transport down with tasks in flight

The in-flight measurements use gated handlers and a 1 second task TTL. One
case settles one task, one runs a local step, and one mixes ten of each. The
window is 1.35 seconds.

| Measurement | N = 1, settle | N = 1, step | N = 20, mixed |
| --- | --- | --- | --- |
| Heartbeats per task | 2 | 2 | 2 |
| Heartbeat spacing | 500 ms | 500 ms | 500 ms |
| `promise.create` | 0 | 1 | 10 |
| `task.fulfill` | 1 | 0 | 10 |
| `task.release` | 0 | 1 | 10 |
| Retries of any one write | 0 | 0 | 0 |
| Function retry attempts charged | 0 | 0 | 0 |

These request counts are the same before and after. A normal handler return
causes one `task.fulfill`. A local step whose write fails releases once
without charging the retry budget. Total write traffic in a fixed window is
bounded by the number of admitted tasks, not by the number of failed
requests.

Heartbeat spacing is deliberately unchanged. It has no jitter because the
interval is half the task TTL and adding jitter could let a lease expire.

The log counts change:

| Request outage logs | Before | After |
| --- | --- | --- |
| Start warning, N = 1 settle | 0 | 1 |
| Per-failure warnings, N = 1 settle | 2 | 0 |
| Per-failure errors, N = 1 settle | 1 | 0 |
| Start warning, N = 1 step | 0 | 1 |
| Per-failure warnings, N = 1 step | 3 | 0 |
| Per-failure errors, N = 1 step | 1 | 0 |
| Start warning, N = 20 mixed | 0 | 1 |
| Per-failure warnings, N = 20 mixed | 12 | 0 |
| Per-failure errors, N = 20 mixed | 20 | 0 |
| Debug detail, N = 20 mixed | 32 | 64 |
| Recovery summary | 0 | 1 |

Per-failure detail remains at debug level. The start line is emitted once.

## Delivery down, request transport up

The subscription ends and the replacement subscribe calls fail. The first
reconnect waits a jittered delay. Later delays use an exponentially growing
ceiling with jitter between half and all of that ceiling.

| Measurement | Before | After |
| --- | --- | --- |
| Attempt spacing | 500, 1,000, 2,000, 4,000 ms | 260, 560, 1,280, 3,450 ms |
| Request-transport calls in 2 s | 2 | 2 |
| Start line | 0 | 1 warning |
| Per-attempt subscribe info lines | 0 | 0 |
| Recovery summary | 0 | 1 info |
| Successful recovery | One subscribe | One subscribe |

The defaults are a 250 ms base and a 5,000 ms ceiling. The ceiling doubles
per failed attempt up to 5,000 ms. At the ceiling the delay is uniform from
2,500 to 5,000 ms, so steady-state attempts are at most 24 per minute per
worker. The ramp reaches that ceiling after six failed attempts. One timer
is outstanding. Every attempt yields to that timer even when the connection
rejects immediately.

The delivery summary counts actual failed subscribe calls. A worker waiting
for an application-owned network to report connected does not send subscribe
requests, so that wait has `failures=none`.

## Both transports down

An in-flight task keeps its lease heartbeat while delivery is lost. The
heartbeat observes the request outage, and the delivery loop observes the
delivery outage. Each transport gets one start line. Per-failure detail stays
at debug. Restoring both transports produces one summary per transport and
the same worker serves new work without a restart.

| Measurement | Before | After |
| --- | --- | --- |
| Request start lines | 0 | 1 |
| Delivery start lines | 0 | 1 |
| Request per-failure warnings and errors | Present | 0 |
| Request recovery summaries | 0 | 1 |
| Delivery recovery summaries | 0 | 1 |
| New work on the same worker | Yes | Yes |

The request summary includes the failed operations, including
`task.heartbeat` and `task.fulfill`. The delivery summary has `failures=none`
when the application-owned network was disconnected and no subscribe call
was made.

## Logs during an outage

The request start line names the transport, the bounded operation, the
bounded reason, and the next action:

```text
worker: request transport unavailable operation=task.heartbeat reason=connection_error next=keep lease renewal on the TTL cadence
```

An idle worker uses `next=probe with bounded jitter`. The delivery start line
has the same shape:

```text
worker: delivery transport unavailable operation=subscribe reason=subscription_ended next=resubscribe with bounded backoff
```

Recovery emits one summary with the duration and failed requests by
operation. Counts reset for the next outage:

```text
worker: request transport restored duration_ms=10500 failures=promise.get:7 reason=connection_error
worker: delivery transport restored duration_ms=5500 failures=none reason=subscription_ended
```

The operation vocabulary is the set of wire operations the worker can send
plus `other`, so the failure map cannot grow with traffic:

`promise.create`, `promise.get`, `promise.register_listener`,
`promise.search`, `promise.settle`, `task.acquire`, `task.fulfill`,
`task.heartbeat`, `task.release`, `task.suspend`, `schedule.create`,
`schedule.get`, `schedule.delete`, `engine.info`, `subscribe`, `other`.

Reasons use this fixed vocabulary:

| Reason | Meaning |
| --- | --- |
| `timeout` | A local request deadline or transport timeout expired. |
| `connection_refused` | The transport refused the connection. |
| `connection_error` | Another connection failure occurred. |
| `disconnected` | The delivery connection reported disconnected. |
| `subscription_ended` | The delivery subscription ended. |
| `status_503` | The engine returned status 503. |
| `status_5xx` | The engine returned another server fault. |
| `status_4xx` | The engine returned a path-level client status such as 401, 403, 408, or 429. |
| `malformed_reply` | A reply could not be parsed. |
| `other` | Any other failure. |

Only that vocabulary is interpolated into the reason field. Raw errors,
payload data, promise ids, task ids, URLs, and credentials never appear in
it. Application errors, malformed requests, lease conflicts, and
unrecognized engine replies keep their original log level. They are not
transport outage noise.

There is no periodic summary. The start line is emitted once per outage and
the recovery line once per recovery. A success with no outage emits no
summary.

## A caller waiting for a result

`Handle::await_result` keeps its existing 300 second budget. One deadline
covers listener setup, registration, and every poll. Transport failures no
longer end a bounded wait early. When the deadline expires the caller gets
the existing `ClientError::AwaitTimeout`. The durable run is not settled,
cancelled, released, or retried.

| Measurement | Before | After |
| --- | --- | --- |
| Request transport down | `NetworkError` after about 100 ms | `AwaitTimeout` at 300,000 ms |
| Run state after the wait | Pending | Pending |
| `promise.get` requests during the wait | 1 | 75 measured, at most 124 |
| `promise.register_listener` requests | 1 | 1 |
| Active subscriptions after the wait | 0 | 0 |
| Pending task growth | 0 | 0 |
| Later wait after recovery | Returns the value | Returns the value |

Poll delays start at 100 ms and double to a 5 second cap, with jitter between
half and all of the current delay. The worst case at the 5 second cap is one
poll per 2.5 seconds. Over the 300 second wait this bounds the wait to 124
`promise.get` requests. The measured run made 75.

With only the notification path down, the polling backstop resolves the
result and leaves no active subscription. Both a failed notification
subscription and a failed listener registration are covered.

The listener address is stable for one transport and promise. The engine
deduplicates listener registrations by address. `LocalNetwork` applies the
same rule, and dropped subscription senders are pruned.

| Waits against one pending run | Before | After |
| --- | --- | --- |
| Distinct listener addresses after 1,000 waits | 1,000 | 1 |
| Listener deliveries after settlement | 1,000 | 1 |
| Active subscriptions after the waits | 0 | 0 |

The engine keeps one listener address per transport and promise until the
promise settles because the wire protocol has no unregister operation.
Different promises and different transports use different addresses.

## Outstanding resources

The outage does not add retained state per failed request. The worker keeps
fixed probe and reconnect timers, a bounded failure map keyed by the
operation vocabulary, and bounded lease bookkeeping.

| Scenario | Delivery subscription | Timers | Tasks and waiters after the window |
| --- | --- | --- | --- |
| Request transport down, idle | 1, unchanged | 1 probe timer | 0 in flight, 0 active request futures |
| Request transport down, tasks in flight | 1, unchanged | 1 probe timer, 1 heartbeat loop | 0 in flight, 0 pending heartbeats, delivery dedupe empty |
| Delivery down | 0 while disconnected | 1 reconnect timer, 1 probe timer | 0 new handlers admitted |
| Both transports down | 0 while disconnected | 1 reconnect timer, 1 probe timer | No queued writes; new work settles on the same worker after recovery |
| Caller wait | 0 local subscriptions after the wait | 0 after the wait | The run is untouched; one engine listener address per transport and promise remains until settlement |

The 20-task test asserts active request futures return to zero. The caller
tests assert 1,000 waits leave one listener address and no active
subscription. The local network test bounds dropped subscription senders.
The warned-lost-ownership set remains bounded at 1,024 entries and is covered
by its existing tests. See
[Resource bounds for finished runs](resource-bounds.md) for the full
per-workload counters, plateaus, and cleanup checks.

## Recovery

Recovery is driven by real request and subscription successes. A successful
request ends the request outage, emits the summary, and resets its counts. A
successful subscribe does the same for delivery. The next outage starts a
fresh start line and fresh counts. Starting a worker clears any previous
outage state.

The worker process is not restarted. The live test stops the engine process,
keeps the delivery subscription, restores the engine, and completes a new
workflow on the same worker.

Three live runs with a 1 second TTL measured:

| Live engine restart | Run 1 | Run 2 | Run 3 |
| --- | --- | --- | --- |
| Probes in the 4 s outage window | 4 | 4 | 3 |
| Probe spacing | 1,030 to 1,498 ms | 1,071 to 1,533 ms | 1,203 to 1,809 ms |
| Outage duration at the summary | 5,395 ms | 5,655 ms | 4,142 ms |
| Request start lines | 1 | 1 | 1 |
| Recovery summaries | 1 | 1 |
| New workflow on the same worker | Yes | Yes | Yes |

## Rules and tests

| Rule | Test |
| --- | --- |
| Idle probes are bounded and jittered | `idle_request_outage_is_jittered_and_logged_once` |
| Request scenarios keep bounded requests and resources | `outage_traffic_measurements_stay_bounded` |
| One request start line and one summary, counts reset | `request_outage_start_summary_and_reset` |
| One settling task writes once and spends no retry budget | `outage_traffic_measurements_stay_bounded` |
| One stepping task writes once and spends no retry budget | `outage_traffic_measurements_stay_bounded` |
| Twenty mixed tasks keep bounded writes, heartbeats, and logs | `outage_traffic_measurements_stay_bounded` |
| Resubscribe attempts are bounded, jittered, and logged once | `delivery_resubscribe_is_bounded_jittered_and_logged_once` |
| Immediate reconnect failures yield to a real timer | `immediate_reconnect_failures_yield_to_a_timer` |
| Reconnect jitter spans its bounds across seeds | `reconnect_jitter_stays_within_half_to_full_across_three_seeds` |
| Probe jitter spans its bounds across seeds | `probe_jitter_spans_one_to_two_cadences_across_three_seeds` |
| Both transports recover and the worker serves new work | `both_transports_down_log_once_and_recover_on_the_same_worker` |
| 503 settlement retries are bounded and jittered | `fulfill_503_retries_are_bounded_and_jittered` |
| Operation and reason vocabularies are bounded | `request_operation_vocabulary_is_bounded`, `outage_counts_use_the_bounded_operation_vocabulary` |
| Failure reasons use the fixed vocabulary | `failure_reasons_use_a_fixed_vocabulary` |
| Starting a worker resets outage state | `starting_a_worker_resets_outage_state` |
| A caller deadline leaves the run and local resources untouched | `caller_wait_uses_the_whole_deadline_and_leaves_the_run_pending` |
| Application errors end a caller wait immediately | `caller_wait_returns_an_application_error_without_waiting_for_the_deadline`, `wait_retries_only_unambiguous_infrastructure_errors` |
| Transport detail excludes application and ambiguous errors | `transport_detail_excludes_application_and_ambiguous_errors` |
| Next actions use the bounded vocabulary | `next_actions_use_the_bounded_vocabulary` |
| Stale recovery does not clear the current outage | `stale_recovery_does_not_clear_the_current_outage` |
| Notification-path failure falls back to polling | `caller_wait_with_only_the_notification_path_down_uses_polling` |
| Repeated waits reuse one listener and leave no residue | `repeated_waits_reuse_one_listener_address` |
| Listener addresses are stable per transport and promise | `listener_addresses_are_stable_per_transport_and_promise` |
| Local listener deliveries and subscription senders are bounded | `local_listener_registrations_are_bounded`, `dropped_subscription_senders_do_not_accumulate` |
| Jitter helpers cover their bounds across seeds | `jitter_helpers_cover_their_bounds_across_three_seeds`, `jitter_helpers_vary_across_three_seeds` |
| A real engine restart is bounded and recovers | `request_outage_is_bounded_logged_once_and_recovers` |

## What is not covered

- A fleet of workers starting at the same instant is not load-tested. Jitter
  is checked per worker, not as a fleet-wide arrival distribution.
- The delivery-down tests use the SDK stand-in and a fake reconnect
  transport. The live test stops the engine process while the broker stays
  up.
- Engine-side listener retention is inferred from the register protocol and
  its deduplication rule, not read from engine internals.
- Direct Tokio task and timer counts are not exposed. The tests assert active
  request futures, subscriptions, retries, and the absence of post-shutdown
  traffic instead.
- HTTP 4xx responses other than the readiness path statuses, malformed
  replies, and lease conflicts remain per-request decisions and are not
  folded into outage summaries.
- Load-balancer behavior and multi-instance engine recovery are outside this
  measurement.
- The live test measures an idle worker across an engine restart. It does not
  load-test a worker with a full task queue.

## Owner decisions

- `Handle::await_result` keeps its existing 300 second budget and
  `ClientError::AwaitTimeout`. No public timeout option or error variant was
  added. A dedicated result-wait variant remains an API decision. Adding a
  variant to this public error enum breaks callers that match it
  exhaustively because it is not `#[non_exhaustive]`.
- Probe eligibility is jittered from one to two cadence intervals only after
  a failed probe. Healthy probes keep the existing cadence.
- Reconnect jitter is half to all of the current ceiling. The first delay is
  now 125 to 250 ms, and the 5,000 ms ceiling produces 2,500 to 5,000 ms
  delays.
- Caller polling jitter is half to all of the current delay, with a 124-poll
  bound over the 300 second wait. `task.fulfill` 503 retries use one to two
  times their existing delays.
- Heartbeats keep their lease-tied cadence and have no jitter.
- One listener address per transport and promise is retained by the engine
  until settlement. Removing it immediately would require a wire-level
  unregister operation.
