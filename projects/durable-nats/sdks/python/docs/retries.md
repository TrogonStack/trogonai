# Retry, recovery, and replacement

Three different mechanisms look like "retry". Keep them separate:

1. The application retry budget decides whether a function that raised runs
   again.
2. Transport recovery handles an engine or broker that was unreachable. The
   worker releases the task without charging an application failure and the
   engine redelivers it.
3. Replacement happens when a worker dies or loses its lease. Another worker
   replays the journal from the last recorded outcomes.

Journal state is run-wide. The application retry counter is also run-wide
when the engine advertises `task.retry_accounting.v1`; otherwise it is
worker-local.

## Counter and budget inventory

| Counter or budget | What increments it | Where it lives | Survives replacement | Safe to branch on in workflow code | Intended use |
| --- | --- | --- | --- | --- | --- |
| `ctx.retry_attempt`, `worker.retry_attempt(task_id)` | One per application failure charged to the retry policy. Transport failures, lease loss, suspension, and replay divergence do not increment it. | Engine-retained `attemptCount` in run-wide mode; worker process memory (`FailedAttempts`) in the fallback | Yes with `task.retry_accounting.v1`; no in the fallback | No. The determinism linter reports it. | Telemetry only |
| `ctx.attempt` (legacy) | Nothing in the Python SDK. It is always `0`. | `Context` for one execution | No, it is always `0` | Yes, but it is a constant, not an attempt count | API compatibility only |
| `ExponentialRetry.max_attempts`, `NeverRetry` | Configuration, not a counter. The policy compares it with the retained count in run-wide mode, or the worker-local count in the fallback. | Registered policy in the worker process | The policy is registered again. Run-wide count is retained; fallback count is not. | N/A | Bound application retries |
| `task.attemptCount` | The engine increments it once per committed retry decision on `task.release`. Acquisition, heartbeat, lease loss, suspend, resume, halt, continue, transport redelivery, and retry timer delivery do not increment it. | Engine task record and acquire reply | Yes | Not exposed to workflow code | Run-wide application retry budget |
| `task.policyId` | The first committed retry decision writes it; later decisions must name the same identity. | Engine task record and acquire reply | Yes | Not exposed to workflow code | Detect an incompatible policy after a deploy |
| `task.failureClass` | The most recent retry decision replaces it. One of `business`, `infrastructure`, `lease_loss`, `cancellation`, `timeout`, or `unknown_provider_outcome`. | Engine task record and acquire reply | Yes | Not exposed to workflow code | Failure telemetry |
| `task.nextRetryAt` | The engine sets it to its current time plus the decision's relative `retryAfter`. | Engine task record and acquire reply | Yes | Not exposed to workflow code | Engine-owned retry scheduling |
| `task.version` (delivery identity, internal) | Each successful task acquisition, including lease handoff | Engine task record | Yes | Not exposed to workflow code, and not an application attempt count | Lease fencing and redelivery identity |
| `task.attempt` (engine delivery count) | First acquisition sets 1. The next acquisition after release or lease expiry increments it. Suspend/resume and halt/continue keep it. | Engine task record and acquire response | Yes | No. It is not exposed on `Context`, and it must not drive workflow branching. | Delivery and replacement telemetry |
| `Client.connect(request_timeout=...)` | No counter. A deadline for one HTTP request. | Transport client | The next operation reconnects; there is no retained budget | N/A | Bound one request. A timeout is infrastructure failure, not an application failure. |
| `Handle.result()` polling fallback | One per client poll while waiting for settlement | Client process | No | N/A | Wait for a result. The fallback polls at 0.5 s, doubling to an 8 s cap. |
| Engine execute redelivery | A release, lease expiry, or broker redelivery | Engine and NATS | Yes | N/A | Transport recovery and replacement |
| In-flight markers (`idempotent=False`) | One per attempt of a non-idempotent task | Engine promises at `<task>/inflight/N` | Yes | Indirectly, through replay | Detect an interrupted external effect, not a retry count |

## 1. Application retry budget

Pass a `RetryPolicy` to `worker.register`. The default is `NeverRetry`.

```python
from durable_nats_sdk import Context, ExponentialRetry


def charge(ctx: Context, order_id: str) -> str:
    ...


worker.register(
    "charge",
    charge,
    retry=ExponentialRetry(
        max_attempts=3,       # initial execution plus two retries
        base_delay_ms=100.0,  # delay before the first retry
        max_delay_ms=10_000.0,
        multiplier=2.0,
        jitter=True,
    ),
)
```

After an application exception the worker reads the retained failure count,
increments it, and calls `policy.next(failure_count)`. `failure_count` is 1
after the first failure.

- `ExponentialRetry.next(n)` returns a delay while `n < max_attempts` and
  `None` otherwise. With `max_attempts=3`, the delays follow the first and
  second failures; the third failure rejects the promise. The total number of
  executions in that worker is three.
- The delay is `min(base_delay_ms * multiplier**(n-1), max_delay_ms)`, with
  optional uniform jitter in `[0, delay]`.
- The worker sleeps, releases the task, and the engine redelivers it. The
  counter survives redeliveries handled by the same worker process.
- On success or terminal rejection the worker forgets the count. Terminal
  rejection settles the promise as `rejected` with the last exception text;
  `handle.result()` raises `ValueError`.

The worker-local mirror is bounded. It evicts the least recently failed task
when it reaches capacity. In the fallback this also resets that task's budget
in this process.

### Run-wide accounting

When `engine.info` advertises `task.retry_accounting.v1`, an application
failure that the policy will retry is committed as a `retry` decision on
`task.release`. The engine increments `attemptCount`, retains `policyId`,
records `failureClass`, and computes `nextRetryAt` in the same write. A
replacement worker reads the retained envelope from the acquire reply and
continues the count instead of starting over.

The engine, not the worker, delays the next offer. In this mode the worker
does not sleep before release: it sends `retryAfter` and the engine's retry
timer publishes the next execute intent. `retryAfter` is a relative delay in
milliseconds from 0 through 31536000000; the policy's seconds are converted
to whole milliseconds and clamped to that window.

Exhaustion stays in the SDK. When the count reaches `max_attempts`, the
worker rejects the promise without sending a retry decision. The engine never
settles a task because the budget is spent.

`policyId` is derived from the registered policy and is stable for that
policy:

- `NeverRetry` is `never`.
- `ExponentialRetry` combines `max_attempts`, `base_delay_ms`,
  `max_delay_ms`, `multiplier`, and `jitter`.
- A custom policy may expose a `policy_id` string. Otherwise the SDK hashes
  the class identity, its own state, and the `next` method source. State held
  only in a closure is invisible, so such a policy must set `policy_id`.

Changing any derived input changes the id. The id is non-empty, at most 256
UTF-8 bytes, and contains no null byte.

The SDK maps only failures it can produce: application exceptions are
`business`, transport and server faults are `infrastructure`, timeouts are
`timeout`, and an interrupted external effect is `unknown_provider_outcome`.
Lease loss and cancellation do not charge the application budget.

### Policy mismatch

If the acquire reply names a retained `policyId` that differs from the id
derived from the registered policy, the worker rejects the run terminally
before invoking the function. It does not adopt the retained policy and does
not charge a different policy. A mismatch returned while committing a retry
decision is handled the same way. The rejection is a typed
`RetryPolicyMismatchError` internally, and the stored rejection value carries
the `retry_policy_mismatch` code.

### Worker-local fallback

When the capability is absent, the worker keeps the worker-local counter. It
sleeps for the policy delay, releases without a `retry` decision, and the
next worker starts with a fresh budget. `ctx.retry_attempt_scope` is
`worker-local`, and a run can execute more application attempts than
`max_attempts` across workers. This mode never claims run-wide durability.

## 2. Transport recovery

A failed request is not charged to the application budget. When a request
raises a transport error or a server fault (status 5xx), the worker releases
the task without recording a failure. The engine redelivers it later. A 4xx
response is an application error, not transport recovery.

`Client.connect(request_timeout=...)` bounds one HTTP request. A timeout leaves
the mutation outcome uncertain, so reconcile by durable identity before
retrying. `LazyNatsNetwork` does not cache a failed connection: the next
operation tries to connect again. `worker.start()` raises
`EngineUnavailableError` when configured capability discovery cannot reach an
engine; a supervisor decides when to call `start()` again.

Transport recovery has no application retry counter. `Handle.result()` has a
separate client-side polling fallback that only waits for settlement.

## 3. Replacement

When a worker dies or loses its lease, the engine delivers the task to another
worker. That worker rebuilds the journal by reading `<task>/0`, `<task>/1`,
and so on, then replays recorded outcomes. Journaled steps, recorded time,
randomness, UUIDs, external waits, and in-flight markers survive. With
`task.retry_accounting.v1`, the application retry counter and its policy
identity survive too. In the fallback, the replacement starts with a fresh
application retry budget.

## Safe telemetry and branching

`ctx.retry_attempt` is for telemetry. It is 0 on the first execution and
increases only when an application failure is charged. Its value is run-wide
when the engine supports retry accounting and worker-local otherwise.
`ctx.retry_attempt_scope` reports which mode applies. Never use either value
to choose steps, arguments, or return values. The determinism linter reports
every read of `ctx.retry_attempt` in a workflow body. If a telemetry read is
intentional, opt out on the `def` line:

```python
def workflow(ctx: Context):  # durable-nats: allow-nondeterminism
    metrics.observe(ctx.retry_attempt)
    ...
```

`ctx.attempt` is different: the Python worker always leaves it at 0, so a
branch on it cannot change across replacement, but it also tells you nothing
about retries. Use `ctx.retry_attempt` for telemetry and neither value for
control flow.

The engine-owned `task.attempt` is durable and survives worker replacement,
but it is not an application retry budget. It is absent until the first
acquisition, starts at 1, and increases only when a new acquisition follows a
release or lease expiry. Suspension, resumption, halt, and continue keep the
same value. Read it from the task record or acquire response for telemetry
only. Never use it to choose steps, arguments, or return values.

Branching on `ctx.retry_attempt` can change the replay path, especially in
the worker-local fallback where replacement resets it. The linter catches
that source pattern. The replay identity check can also catch a changed step
at the same journal position, but it cannot catch a branch that only changes
unrecorded side effects or a return value.

## Reconcile provider state before retrying

After an ambiguous failure of an external call, do not use an attempt counter
to guess whether the effect happened. Read the provider's state with a stable
key derived from the durable workflow identity:

```python
def checkout(ctx: Context, order_id: str):
    key = f"{ctx.corr_id}/charge"
    receipt = yield ctx.step(charge_once, order_id, key)
    return receipt


def charge_once(ctx: Context, order_id: str, key: str) -> str:
    try:
        return provider.charge(order_id, idempotency_key=key)
    except TimeoutError:
        # The charge may have succeeded. Ask before retrying.
        existing = provider.lookup(idempotency_key=key)
        if existing is not None:
            return existing
        raise
```

If the provider has no record, re-raise and let the application retry policy
decide. If it does, return the recorded result. The key must not depend on an
attempt counter.
