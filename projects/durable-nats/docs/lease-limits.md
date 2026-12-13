# Task execution limits

`serve`, `connect-serve`, and `dev` accept
`--task-execution-limit <milliseconds>`. The default is no limit, which keeps
current behavior: a worker can keep a task acquired indefinitely while its
heartbeats arrive before the lease expires.

## What the limit bounds

The limit bounds one acquisition of a task. The clock starts when the engine
commits the acquisition, through `task.create` or `task.acquire`, and includes
time the task spends queued inside the worker before its handler starts.
Heartbeats can extend the lease only up to that deadline. The engine also caps
the lease timeout at the deadline, so a missing heartbeat cannot extend
ownership past it.

At the deadline the engine returns the task to the runnable state with the
same transition used for lease expiry. A replacement worker can acquire the
task at the next version. The previous owner is fenced by task state and
version:

- A heartbeat from the old owner receives the normal `200` response with an
  empty body. The heartbeat protocol has no per-item confirmation, so this
  response does not mean the lease was extended.
- A fulfill from the old owner receives `409 conflict`.
- The task's execute delivery is published again and its timeout schedule
  becomes a retry timeout, exactly as after lease expiry.

The limit is not a handler timeout. It does not stop or cancel application
code, interrupt a provider call, or prove that an external effect did not
happen. The old process may keep running. The engine only prevents it from
settling the task or extending ownership after the deadline.

## Choosing a value

Workers choose the lease TTL on each acquisition and typically heartbeat at
half that interval. Choose the execution limit relative to both:

- Keep the limit above the lease TTL so a healthy worker can renew at least
  once. A limit at or below the TTL makes the first lease end at the limit.
- Leave headroom above the normal handler duration, including the local
  admission wait, so a slow but healthy attempt is not fenced.
- Treat the limit as the point at which a stuck attempt becomes retryable,
  not as a latency target. A handler that legitimately needs longer should
  be split into smaller steps or given a higher limit.

The effective lease deadline is
`min(now + lease TTL, acquisition time + execution limit)`. Raising the limit
does not change the lease TTL; it only changes how many renewals are allowed.

## What an operator sees

There is no new wire operation, status code, or metric for the limit. When it
fires, the task becomes `pending`, a new execute delivery is queued, and the
version stays unchanged until a replacement acquires the task. `task.get` and
`durable-nats status` show the pending task. The old owner's heartbeat still
receives `200`, while its fulfill receives `409`.

If the attempt left an in-flight effect marker, `promises inspect` reports the
same `interrupted` reason with `unknown` authority as it does after lease
expiry. The external effect must be reconciled before retrying it.

## Interrupted effects

A task reclaimed by the execution limit follows the normal interrupted-effect
policy; it does not introduce a new outcome. For a function registered as not
idempotent, a replacement worker sees the pending in-flight marker and
records an interrupted rejection instead of running the effect again. The
marker means the provider outcome is unknown: the original call may still be
running, may have completed, or may never have reached the provider.

Idempotent functions may be retried after the replacement acquires the task.
For non-idempotent effects, reconcile the provider state before allowing a
retry, using provider evidence or an idempotency contract.

## Compatibility

The acquisition start is persisted only while a limit is configured, and it
is not part of the wire protocol. State written with no limit configured has
the same shape as before. An engine without execution-limit support can read
the state; it ignores the limit.

The limit applies to acquisitions made while it is configured. An acquisition
that predates the limit has no recorded start time and remains governed by its
existing lease. Let such work finish or be reacquired under the configured
limit before relying on the bound.

## Compensation writes

Compensation records survive lease loss and later acquisitions. A new
compensation mutation must present the current task pid and version; a stale
holder receives `lease_holder_mismatch` or `not_acquired`, the same fencing
model as other leased writes. An exact replay of an already settled action
outcome is read-only and does not require a live lease.

While compensation is open, `task.fulfill`, direct `promise.settle`, and a
`task.fence` nested `promise.settle` refuse to settle the root with
`compensation_open`. This prevents a worker or caller from closing the run
while cleanup is still in progress. The engine settles the root after the
compensation aggregate becomes terminal, using the original failure value.
The lease limit still does not stop application code, and it cannot undo a
provider effect that is already in flight. Provider idempotency or lookup
remains an application requirement.
