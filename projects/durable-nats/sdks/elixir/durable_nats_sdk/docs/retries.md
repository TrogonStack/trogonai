# Retry, recovery, and replacement

Three different mechanisms look like "retry". Keep them separate:

1. The application retry budget decides whether a function that raised runs
   again.
2. Transport recovery handles an engine or broker that was unreachable. The
   worker releases the task without charging an application failure and the
   engine redelivers it.
3. Replacement happens when a worker dies or loses its lease. Another worker
   replays the journal from the last recorded outcomes.

Journal state is run-wide. The application retry counter is run-wide when the
engine advertises `task.retry_accounting.v1`; otherwise it is worker-local.
`DurableNats.Context.retry_attempt_scope/1` and
`DurableNats.Worker.retry_accounting_mode/1` report which one is in use.

## Counter and budget inventory

| Counter or budget | What increments it | Where it lives | Survives replacement | Safe to branch on in workflow code | Intended use |
| --- | --- | --- | --- | --- | --- |
| `DurableNats.Context.retry_attempt/1`, `DurableNats.Worker.retry_attempt/2` | One per application failure charged to the retry policy. Transport failures, lease loss, suspension, and replay divergence do not increment it. | The engine task retry envelope with `task.retry_accounting.v1`. Otherwise worker process memory (`DurableNats.Attempts` ETS table). | Yes with the capability. No without it. | No. The determinism linter reports it. | Telemetry only |
| `DurableNats.Context.retry_attempt_scope/1`, `DurableNats.Worker.retry_accounting_mode/1` | Nothing. Reports `:run_wide` or `:worker_local` for one execution or worker. | Context or worker process. | N/A | No | Label attempt telemetry without guessing |
| Engine retry envelope: `task.attemptCount`, `task.policyId`, `task.failureClass`, `task.nextRetryAt` | Exactly one on a `task.release` that carries a retry decision. Acquisition, heartbeat, lease expiry, suspend, resume, halt, continue, and transport redelivery do not charge it. | Engine task record and acquire reply. | Yes | No. The count is exposed only through the existing attempt telemetry. | Retain the application budget across workers |
| `DurableNats.RetryPolicy.max_attempts` | Configuration, not a counter. The policy compares it with the retained failure count, or with the worker-local count when the capability is absent. | Registered policy in the worker process | Policy only, not its count | N/A | Bound application retries |
| Retry `policyId` | Nothing. It is derived from the registered policy. | Sent with each retry decision and retained by the engine. | Yes | N/A | Prove that a retained count belongs to the same policy |
| `task.version` (delivery identity, internal) | Each successful task acquisition, including lease handoff | Engine task record | Yes | Not exposed to workflow code, and not an application attempt count | Lease fencing and redelivery identity |
| `task.attempt` | First acquisition sets 1. The next acquisition after release or lease expiry increments it. Suspend, resume, halt, and continue keep it. | Engine task record and acquire response | Yes | No. Telemetry only; branching on it can change the replay path. | Observe durable acquisition count, not a retry budget. |
| `DurableNats.Client.connect(request_timeout_ms: ...)` | No counter. A deadline for one HTTP request. | Transport client | The next operation reconnects; there is no retained budget | N/A | Bound one request. A timeout is infrastructure failure, not an application failure. |
| `DurableNats.Handle.result/2` polling fallback | One per client poll while waiting for settlement | Client process | No | N/A | Wait for a result. The fallback polls at 0.5 s, doubling to an 8 s cap. |
| Engine execute redelivery | A release, lease expiry, or broker redelivery | Engine and NATS | Yes | N/A | Transport recovery and replacement |
| In-flight markers (`idempotent: false`) | One per attempt of a non-idempotent task | Engine promises at `<task>/inflight/N` | Yes | Indirectly, through replay | Detect an interrupted external effect, not a retry count |

## 1. Application retry budget

Pass a `:retry` option when registering a function. The default is
`DurableNats.RetryPolicy.default/0`, exponential back-off with three attempts.

```elixir
functions = %{
  "charge" =>
    {&charge/2,
     retry:
       DurableNats.RetryPolicy.exponential(
         max_attempts: 3,
         base_delay_ms: 100,
         max_delay_ms: 10_000,
         multiplier: 2,
         jitter: true
       )}
}
```

After an application exception the worker computes the failure count and
calls `DurableNats.RetryPolicy.next_delay_ms/2`. The count is 1 after the
first failure. With run-wide accounting the count comes from the acquire
reply's `attemptCount`; with the fallback it comes from
`DurableNats.Attempts.record_failure/2`.

- `max_attempts` includes the initial execution. With `max_attempts: 3`, the
  first and second failures return delays and the third rejects the promise.
  The total number of executions is three across all workers with run-wide
  accounting, and three per worker with the fallback. An integer
  `max_attempts` is from 1 to 2^53 - 1; `:infinity` is the unbounded value.
  `base_delay_ms` and `max_delay_ms` are from 0 to 2^53 - 1. The
  compensation retry tag uses the same bounds.
- For failure `n`, the delay is
  `min(base_delay_ms * multiplier^(n-1), max_delay_ms)`. Jitter adds
  `uniform(0, base_delay_ms)` before the cap.
- With run-wide accounting the worker sends `task.release` with a retry
  decision and does not sleep first. The engine schedules the next delivery
  from `retryAfter`.
- With the worker-local fallback the worker sleeps, releases without a retry
  decision, and the engine redelivers it.
- On success or terminal rejection the worker clears its local telemetry
  cache. Terminal rejection settles the promise as `rejected` with the last
  exception text. Exhaustion rejects in the SDK without sending another retry
  decision, so the engine never settles a task because a budget is spent.

### Run-wide accounting

The engine advertises `task.retry_accounting.v1` in `engine.info`. The worker
resolves that capability once per start. When it is present:

- the acquire reply carries `attemptCount`, `policyId`, `failureClass`, and
  `nextRetryAt` after the first charged failure;
- the worker uses `attemptCount` from that reply as the retry budget, including
  in a replacement worker;
- a retryable application failure is committed by `task.release` with
  `{ policyId, failureClass, retryAfter }`, and the engine increments
  `attemptCount` in the same write;
- exhaustion stays in the SDK.

Lease loss, worker loss, acquisition, heartbeat, suspend, resume, halt,
continue, transport redelivery, and retry-timer delivery do not charge the
budget.

### Retry policy identity

`DurableNats.RetryPolicy.policy_id/1` derives a stable id from
`max_attempts`, `base_delay_ms`, `max_delay_ms`, `multiplier`, and `jitter`.
The id is `retry-policy-v1:` followed by the lowercase SHA-256 hex digest of
the canonical policy values, and is at most 80 bytes. Changing any of those
values changes the id. The engine retains that id with the first charge and
rejects a later decision from a different id. Policy migration is not
provided; start a new run to change policy.

### Failure classes

The retry decision uses the engine's class vocabulary:

| SDK failure | Class |
| --- | --- |
| Ordinary application exception, `DurableNats.RequestError`, or another error not listed below | `business` |
| `DurableNats.InterruptedError`, whose external effect may have happened | `unknown_provider_outcome` |
| `DurableNats.ChildRejectedError` or `DurableNats.ExternalWait.RejectedError` with state `"rejected_timedout"` | `timeout` |
| `DurableNats.ChildRejectedError` or `DurableNats.ExternalWait.RejectedError` with state `"rejected_canceled"` | `cancellation` |

Infrastructure and lease-loss paths release without a decision, so they do not
emit a failure class or charge the budget. The wire reader still validates all
six classes the engine accepts.

### Retry policy mismatch

`DurableNats.RetryPolicyMismatchError` is the typed error for a retained
policy id that differs from the registered policy. The worker fails the run
terminally instead of executing under an incompatible budget:

- when the acquire reply already carries a different `policyId`, the handler
  is not invoked and the promise is rejected;
- when the engine answers a retry release with 409 and
  `data.code == "retry_policy_mismatch"`, the worker rejects the promise
  instead of retrying or swallowing the conflict.

The rejection value carries `workflow:error: retry_policy_mismatch` and a JSON
description in the `error` header. The typed error exposes
`expected_policy_id` and `provided_policy_id` when the reply carries them.

### The budget is worker-local without the capability

When `task.retry_accounting.v1` is absent, `engine.info` is unavailable, or a
custom transport does not advertise capabilities, the budget remains
worker-local. In that path:

- the worker sends no `retry` object on `task.release`;
- `DurableNats.Context.retry_attempt_scope/1` is `:worker_local`;
- `DurableNats.Worker.retry_accounting_mode/1` is `:worker_local`;
- replacement starts a fresh budget.

If worker one charges two failures and dies, worker two starts with
`retry_attempt == 0` and a full `max_attempts` budget. A run can therefore
execute more application attempts than `max_attempts` across workers. This is
the fallback contract, not durable accounting.

The local backend reports `task.retry_accounting.v1` and
`:task_retry_accounting` as false. A direct local release carrying a retry
decision returns `DurableNats.Local.UnsupportedOperationError` and leaves the
local state unchanged.

## 2. Transport recovery

A failed request is not charged to the application budget.

- A `task.fence` or `task.suspend` failure with a transport error or a 5xx
  status raises `DurableNats.TransientError`. The worker releases the task
  without calling `DurableNats.Attempts.record_failure/2`, and the engine
  redelivers it.
- A 4xx response is an application error, not transport recovery. It raises
  `DurableNats.RequestError` and goes through the retry policy.
- A recognized 409 on a task-scoped write (`task.fence`, `task.suspend`,
  `task.fulfill`, `task.release`, or `task.halt`) means another worker holds
  the task. Context writes raise `DurableNats.LeaseLostError`; worker
  settlements log the lost ownership. The worker stops heartbeating that task
  version, abandons the attempt, and clears the local count without releasing
  or settling it.
- Replay divergence releases the task without charging the budget. Suspension
  also does not charge it.

`DurableNats.Client.connect(request_timeout_ms: ...)` bounds one HTTP request.
A timeout leaves a mutation outcome uncertain, so reconcile by durable
identity before retrying. `DurableNats.Worker.start_link/3` returns
`{:error, %DurableNats.EngineUnavailableError{}}` when required discovery
cannot reach an engine; a supervisor decides when to call it again.

Transport recovery has no application retry counter.
`DurableNats.Handle.result/2` has a separate client-side polling fallback that
only waits for settlement.

## 3. Replacement

When a worker dies or loses its lease, the engine delivers the task to another
worker. That worker rebuilds the journal by reading `<task>/0`, `<task>/1`,
and so on, then replays recorded outcomes. Journaled steps, recorded time,
randomness, UUIDs, external waits, and in-flight markers survive.

With `task.retry_accounting.v1`, the acquire reply also carries the retained
retry envelope, so the replacement worker continues the same budget. Without
it, the application retry counter does not survive.

## Safe telemetry and branching

`DurableNats.Context.retry_attempt/1` is for telemetry. It is 0 on the first
execution and increases only when an application failure is charged. Its
meaning is labeled by `DurableNats.Context.retry_attempt_scope/1`:

- `:run_wide`: the retained engine count, including across replacement;
- `:worker_local`: the count in this worker process, which a replacement
  restarts.

`DurableNats.Worker.retry_attempt/2` reads the same count outside workflow
code, and `DurableNats.Worker.retry_accounting_mode/1` reports the mode. The
mode is `:worker_local` until the capability has been observed; it never
claims durability for the fallback.

The engine task record separately exposes `task.attempt`. It is absent until
the first acquisition, starts at 1, and increments only when an acquisition
follows a release or lease expiry. It survives worker replacement, but it can
include lease handoffs that are not application failures. Use it for telemetry
only, never to choose workflow steps, arguments, or return values.

The determinism linter reports every direct read of
`DurableNats.Context.retry_attempt/1` in a workflow body. If a telemetry read
is intentional, opt out on the function:

```elixir
@durable_nats_allow_nondeterminism true
def workflow(ctx, args) do
  Metrics.observe(DurableNats.Context.retry_attempt(ctx))
  ...
end
```

Never use an attempt count or its scope to choose steps, arguments, or return
values. Branching on them can change the replay path after replacement. The
linter catches the direct source pattern. The replay identity check can also
catch a changed step at the same journal position, but it cannot catch a
branch that only changes unrecorded side effects or a return value. The linter
does not follow helper functions, so a counter read hidden in a helper is not
reported.

## Reconcile provider state before retrying

After an ambiguous failure of an external call, do not use an attempt counter
to guess whether the effect happened. Read the provider's state with a stable
key derived from the durable workflow identity:

```elixir
def checkout(ctx, order_id) do
  key = "#{order_id}/charge"
  {:ok, receipt} = DurableNats.Context.run(ctx, "charge_once", [order_id, key])
  receipt
end

def charge_once(_ctx, [order_id, key]) do
  case Payments.charge(order_id, idempotency_key: key) do
    {:ok, receipt} ->
      receipt

    {:error, :timeout} ->
      # The charge may have succeeded. Ask before retrying.
      case Payments.lookup(idempotency_key: key) do
        {:ok, receipt} -> receipt
        :error -> raise "charge outcome unknown"
      end
  end
end
```

If the provider has no record, raise and let the application retry policy
decide. If it does, return the recorded result. The key must not depend on an
attempt counter.
