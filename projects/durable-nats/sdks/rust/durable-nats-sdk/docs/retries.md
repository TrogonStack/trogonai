# Retry, recovery, and replacement

Three different mechanisms look like "retry". Keep them separate:

1. The application retry budget decides whether a function that returned
   `Err` runs again.
2. Transport recovery handles an engine or broker that was unreachable. The
   worker releases the task without charging an application failure and the
   engine redelivers it.
3. Replacement happens when a worker dies or loses its lease. Another worker
   replays the journal from the last recorded outcomes.

Journal state is run-wide. The application retry counter is run-wide when the
engine advertises `task.retry_accounting.v1`; otherwise it is worker-local.
`ctx.retry_attempt_scope()` reports which mode one execution used.

## Counter and budget inventory

| Counter or budget | What increments it | Where it lives | Survives replacement | Safe to branch on in workflow code | Intended use |
| --- | --- | --- | --- | --- | --- |
| `ctx.retry_attempt()`, `ctx.attempt()`, `Worker::retry_attempt(task_id)`, `Client::retry_attempt(task_id)`, `Registry::retry_attempt(task_id)` | One per application failure charged to the retry policy. Transport failures, lease loss, suspension, and replay divergence do not increment it. | The engine task retry envelope with `task.retry_accounting.v1`. Otherwise worker process memory (`FailureLedger`, shared by clones of one `Registry`). Context values are snapshots for one execution. | Yes with the capability. No without it. | No. The `#[function]` lint warns on direct `ctx` reads. | Telemetry only |
| `ctx.retry_attempt_scope()` | Nothing. It is `run-wide` or `worker-local` for one execution. | Context for one execution. | N/A | No | Label attempt telemetry without guessing |
| Engine retry envelope: `task.attempt_count`, `task.policy_id`, `task.failure_class`, `task.next_retry_at` | Exactly one on a `task.release` that carries a retry decision. Acquisition, heartbeat, lease expiry, suspend, resume, halt, continue, and transport redelivery do not charge it. | Engine task record and acquire reply. | Yes | No. The count is exposed only through existing attempt telemetry and must not drive workflow branching. | Retain the application budget across workers |
| `RetryPolicy.max_attempts` | Configuration, not a counter. The policy compares it with the retained `attempt_count` in run-wide mode, or the worker-local failure count in fallback mode. | Registered policy in the worker process | The policy is registered again; the retained count belongs to the policy id | N/A | Bound application retries |
| Retry `policy_id` | Nothing. An explicit id wins; otherwise a stable digest of the policy configuration. | Sent with each retry decision and retained by the engine. | Yes | N/A | Prove that a retained count belongs to the same policy |
| Retry delay state (`base_delay_ms`, `multiplier`, `max_delay_ms`) | Nothing increments it. A delay is computed from the charged failure number after an application failure. | Registered policy in the worker process | The policy is registered again; the retained count is engine-side | N/A | Delay before release. It is not journaled and not a replay input. |
| `task.version` (delivery identity, internal) | Each successful task acquisition, including lease handoff | Engine task record | Yes | Not exposed to workflow code, and not an application attempt count | Lease fencing and redelivery identity |
| `task.attempt` (engine acquisition count) | Each successful acquisition after a release or lease expiry, including a re-acquisition through `task.create` | Engine task record | Yes | No. Never use it to choose steps, arguments, or return values. | Telemetry only |
| `ClientConfig::request_timeout` | No counter. A deadline for one Connect-RPC request. | Transport client | No retained budget | N/A | Bound one request. A timeout is infrastructure failure, not an application failure. |
| `Handle::await_result` wait budget and polling fallback | One poll per wait iteration while waiting for settlement | Client process | No | N/A | Wait for a result. A 300 s budget covers listener and polling. Polling starts at 100 ms and doubles to a 5 s cap with jitter; transport failures are retried until `AwaitTimeout` at the deadline. |
| `task.fulfill` 503 retries | One per 503 response, at most five retries | Worker process, local to the settle call | No | N/A | Repeat settlement after a server 503, with jittered delays from 100, 200, 400, 800 and 1600 ms up to twice each value. Transport recovery, not an application failure. |
| Engine execute redelivery | A release, lease expiry, or broker redelivery | Engine and NATS | Yes | N/A | Transport recovery and replacement |
| In-flight markers (`RegistrationOptions::not_idempotent()`) | One per attempt of a non-idempotent task | Engine promises at `<task>/inflight/N` | Yes | Indirectly, through replay | Detect an interrupted external effect, not a retry count |
| Lease TTL and heartbeat | No counter. The heartbeat renews the lease every `ttl / 2`, with a 500 ms minimum. | Worker process and engine lease | The lease identity survives; no retry budget is stored | N/A | Keep a lease alive. Expiry lets another worker replace this one. |

## 1. Application retry budget

Pass a `RetryPolicy` to `register_with_policy`, or set it through
`RegistrationOptions::retry_policy`. The default is
`RetryPolicy::default_policy()`.

```rust
use durable_nats_sdk::retry::RetryPolicy;

let policy = RetryPolicy {
    max_attempts: 3,
    base_delay_ms: 100,
    max_delay_ms: 10_000,
    multiplier: 2.0,
    policy_id: None,
};
```

After an application error the worker asks the policy whether another
execution is allowed.

- `max_attempts` includes the initial execution. With `max_attempts = 3`, the
  first and second failures release the task and the third rejects the
  promise. The total number of executions across all workers is three in
  run-wide mode, and three per worker in fallback mode.
  `RetryPolicy::no_retry()` sets `max_attempts = 1`, so the function runs once.
  `max_attempts = 0` also allows only the initial execution.
- For failure `n`, starting at 1, the delay is
  `min(base_delay_ms * multiplier^(n-1), max_delay_ms)` plus uniform jitter in
  `[0, base_delay_ms)`. The cap applies before jitter, so the result can be as
  large as `max_delay_ms + base_delay_ms - 1`. A zero base delay gives a zero
  delay. In fallback mode the worker sleeps before release. In run-wide mode
  the worker sends the delay as `retryAfter` and the engine schedules the next
  delivery from its own clock.
- The counter survives redeliveries handled by the same worker process. The
  value read by `ctx.retry_attempt()` is the count before the current
  execution, so it is `0`, `1`, `2` across three executions with
  `max_attempts = 3`.
- On success or terminal rejection acknowledged by the engine, the worker
  forgets the count. Terminal rejection settles the root promise as
  `rejected` with the error text; `Handle::await_result()` returns
  `ClientError::Rejected(reason)`.

The worker-local `FailureLedger` holds at most `FAILURE_LEDGER_CAPACITY`
entries and clears before inserting a new id at the bound. Entries are removed
when a task resolves, is rejected, is abandoned after lease loss, or is found
already acquired or missing by `task.acquire`.

### Run-wide accounting

When `engine.info` advertises `task.retry_accounting.v1`, the acquire reply
carries `attemptCount`, `policyId`, `failureClass`, and `nextRetryAt` after
the first charged failure. The worker uses `attemptCount` as the budget and
sends a retry decision on `task.release`; the engine increments the count in
the same write. Exhaustion stays in the SDK, which rejects the promise without
sending another decision.

Lease loss, worker loss, acquisition, heartbeat, suspend, resume, halt,
continue, transport redelivery, and retry-timer delivery do not charge the
budget. The local emulator and worker tests are pinned by
`local_retry_envelope_is_exposed_and_mismatch_is_typed`,
`run_wide_worker_commits_decisions_and_exhausts_at_max_attempts`,
`replacement_worker_continues_the_retained_budget`, and
`lease_loss_does_not_consume_the_retry_budget`.

### Retry policy identity

`policyId` is the explicit `RetryPolicy::policy_id` when set. Otherwise it is
a SHA-256 digest of the retry limit, base delay, maximum delay, and multiplier
bits, formatted as `retry-v1:<hex>`. Changing any of those inputs changes the
id. The policy's behavior is only this arithmetic, so no hidden code or
closure state is omitted. An id is non-empty, at most 256 UTF-8 bytes, and
contains no null bytes. `retry_policy_identity_is_stable_and_config_bound`,
`retry_policy_identity_rejects_invalid_explicit_ids`, and
`retry_policy_id_type_enforces_engine_bounds` pin these rules.

### Failure classes

The retry decision maps SDK errors to the engine's vocabulary:

| SDK failure | Class |
| --- | --- |
| Ordinary application error, `ClientError::Rejected`, codec and validation errors | `business` |
| `ClientError::is_infrastructure()` values, such as a 5xx server error | `infrastructure` |
| `ClientError::LeaseLost` | `lease_loss` |
| `ClientError::AwaitTimeout`, `RequestTimeout`, `PromiseTimedOut` | `timeout` |
| `ClientError::Interrupted`, whose external effect may have happened | `unknown_provider_outcome` |

`RunCanceled` and `ParentCanceled` use `cancellation` and are handled without
charging a retry. `retry_failure_classes_cover_sdk_failures` pins the mapping.
Ordinary transport and lease paths release without a decision and therefore
never charge one.

### Retry policy mismatch

`ClientError::RetryPolicyMismatch` is the typed error for a retained policy id
that differs from the registered policy. The worker fails the run terminally:

- when the acquire reply already carries a different `policyId`, the handler
  is not invoked and the promise is rejected;
- when the engine answers a retry release with 409 and
  `data.code == "retry_policy_mismatch"`, the worker rejects the promise
  instead of retrying or swallowing the conflict.

The rejection value carries `workflow:error: retry_policy_mismatch`. Policy
migration is not provided. To change a policy mid-run, start a new run.
`retained_policy_mismatch_rejects_before_the_handler_runs` and
`release_mismatch_is_a_terminal_typed_rejection` pin both paths.

### Capability fallback

When the capability is absent, discovery fails, or a custom transport cannot
be discovered, the worker stays worker-local:

- the release carries no `retry` object;
- `ctx.retry_attempt_scope()`, `Worker::retry_accounting_mode()`, and
  `Client::retry_accounting_mode()` report `worker-local`;
- a replacement starts a fresh budget.

If worker one charges two failures and dies, worker two can execute another
full `max_attempts`. This is the fallback contract, not durable accounting.
`worker_local_fallback_sends_no_retry_decision` and
`local_retry_accounting_is_opt_in` pin it.

## 2. Transport recovery

A failed request is not charged to the application budget.

- A transport error or a 5xx response from a `ctx` call marks the attempt
  aborted. The worker releases the task without recording a failure. A 4xx
  response is an application error and goes through the retry policy.
- A `task.suspend` transport error or 5xx releases the task without charging
  the budget. A 4xx raises `ClientError::SuspendRefused` and counts as an
  application failure. A 409 means another worker holds the task: the worker
  abandons the attempt and clears the local count without releasing or
  settling.
- `task.fulfill` retries a 503 up to five times with 100, 200, 400, 800 and
  1600 ms delays. If the settlement still fails, the error propagates. A
  settlement failure does not increment the application counter, and other
  settlement errors leave it untouched.
- If `task.release` fails after an application failure, the failure that
  already happened stays charged in the worker-local ledger. A transport
  error on release does not add another charge. A 409 clears the local count
  because the lease moved. A `retry_policy_mismatch` 409 instead rejects the
  run with `ClientError::RetryPolicyMismatch`.
- Heartbeat failures are logged. If the lease expires, the task is delivered
  to another worker as a replacement.

`ClientConfig::request_timeout` bounds one Connect-RPC request. A timeout
leaves a mutation outcome uncertain, so reconcile by durable identity before
retrying. `Worker::admit` returns `EngineUnavailable` when configured
discovery cannot reach an engine; a supervisor decides when to call `start`
again.

Transport recovery has no application retry counter.
`Handle::await_result()` has a separate client-side wait budget and polling
fallback that only waits for settlement.

## 3. Replacement

When a worker dies or loses its lease, the engine delivers the task to another
worker. That worker rebuilds the journal by reading `<task>/0`, `<task>/1`,
and so on, then replays recorded outcomes. Journaled steps, recorded time,
randomness, UUIDs, external waits, and in-flight markers survive. The
application retry counter survives only with `task.retry_accounting.v1`.

## Safe telemetry and branching

`ctx.retry_attempt()` is for telemetry. `ctx.attempt()` is a documented alias
for the same counter. It is 0 on the first execution and increases only when
an application failure is charged. `ctx.retry_attempt_scope()` labels the
counter as `run-wide` or `worker-local`. Neither value may choose steps,
arguments, or return values.

`Worker::retry_attempt(task_id)`, `Client::retry_attempt(task_id)`, and
`Registry::retry_attempt(task_id)` read the same count outside workflow code.
`Worker::retry_accounting_mode()` and `Client::retry_accounting_mode()` report
the current scope without starting a request.

The `#[function]` lint warns on direct reads of `ctx.retry_attempt()` and
`ctx.attempt()` in an annotated body. If a telemetry read is intentional, opt
out on the function:

```rust
use durable_nats_macros::function;
use durable_nats_sdk::context::Context;
use durable_nats_sdk::error::Result;

#[function(allow_nondeterminism)]
async fn record_retry_telemetry(ctx: Context) -> Result<()> {
    let retry_attempt = ctx.retry_attempt();
    tracing::info!(retry_attempt, "application retry telemetry");
    Ok(())
}
```

The lint also warns on direct ambient recorded-value samplers
(`Uuid::sample()`, `UnitInterval::sample()`, `EpochMillis::now()`) and points
to `ctx.uuid()`, `ctx.random()`, and `ctx.now()`.

The lint reads tokens. It does not follow helper functions, inspect closures
passed directly to `register`, resolve `use` aliases, or see `.attempt()`
through a receiver other than `ctx`. It matches `.retry_attempt()` on any
receiver. A counter read hidden in a helper or a raw closure is not reported.

Branching on `retry_attempt()` can change the replay path after a retry or a
replacement. The replay identity check can catch a changed step at the same
journal position, but it cannot catch a branch that only changes unrecorded
side effects or a return value. Keep the counter out of control flow even
when no journaled call changes.

The engine task record has its own `task.attempt` counter. It is absent until
the first acquisition, starts at 1, increments only when an acquisition follows
a release or lease expiry, and keeps its value across suspend/resume and
duplicate acquisitions. Unlike the worker-local counter, it survives worker
replacement. It is still not a replay input: a branch on it can take a
different path when the acquisition history differs. Use it for telemetry and
keep it out of workflow control flow for the same reason as
`ctx.retry_attempt()`. The engine rules are pinned by
`local_first_acquisition_starts_attempt_one`,
`local_release_then_acquire_starts_the_next_attempt`,
`local_lease_expiry_then_acquire_starts_the_next_attempt`,
`local_suspend_resume_keeps_the_same_attempt`, and
`local_duplicate_acquire_and_repeated_create_do_not_advance_attempt`.
`local_attempt_survives_worker_replacement` covers replacement.
`a_branch_on_the_attempt_counter_diverges_at_replay_after_replacement` shows
the replay hazard for an attempt-counter branch.

## Reconcile provider state before retrying

After an ambiguous failure of an external call, do not use an attempt counter
to guess whether the effect happened. Read the provider's state with a stable
key derived from the durable workflow identity. Inside an executing child,
`ctx.provider_key()` derives the key from the origin, root run, and child ID.
After `ClientError::Interrupted { child_id }`, use
`ctx.provider_key_for_step(child_id)`.

```rust
use durable_nats_macros::function;
use durable_nats_sdk::context::Context;
use durable_nats_sdk::error::Result;
use durable_nats_sdk::provider::ProviderKey;

struct Timeout;

fn charge_once(
    key: &ProviderKey,
    charge: impl FnOnce(&str) -> std::result::Result<String, Timeout>,
    lookup: impl FnOnce(&str) -> Option<String>,
) -> Result<String> {
    match charge(key.as_str()) {
        Ok(receipt) => Ok(receipt),
        Err(Timeout) => {
            lookup(key.as_str()).ok_or_else(|| anyhow::anyhow!("charge outcome unknown").into())
        }
    }
}

#[function]
async fn charge(ctx: Context, order_id: String) -> Result<String> {
    let key = ctx.provider_key();
    charge_once(&key, |key| Ok(format!("{order_id}:{key}")), |_key| None)
}
```

If the provider has no record, return the error and let the application retry
policy decide. If it does, return the recorded result. The key must not depend
on an attempt counter. `ProviderKey::from_parts(origin, run_id, step_id)` is
available when the durable identities are already held outside a context.
