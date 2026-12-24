# Retry, recovery, and replacement

Three different mechanisms look like "retry". Keep them separate:

1. The application retry budget decides whether a function that threw runs
   again.
1. Transport recovery handles an engine or broker that was unreachable. The
   worker releases the task without charging an application failure and the
   engine redelivers it.
1. Replacement happens when a worker dies or loses its lease. Another worker
   replays the journal from the last recorded outcomes.

Journal state is run-wide. The application retry counter is run-wide when the
engine advertises `task.retry_accounting.v1`; otherwise it is worker-local.
`ctx.retryAttemptScope` tells you which one an execution used.

## Counter and budget inventory

| Counter or budget | What increments it | Where it lives | Survives replacement | Safe to branch on in workflow code | Intended use |
| --- | --- | --- | --- | --- | --- |
| `ctx.retryAttempt`, `ctx.attempt`, `worker.retryAttempt(taskId)` | One per application exception charged to the retry policy. Transport failures, lease loss, suspension, and replay divergence do not increment it. | The engine task retry envelope when `task.retry_accounting.v1` is available. Otherwise worker process memory (`attemptCounts`). The context values are snapshots for one execution. | Yes with the capability. No without it. | No. The determinism linter reports direct reads. | Telemetry only |
| `ctx.retryAttemptScope` | Nothing. It is `"run-wide"` or `"worker-local"` for one execution. | Context for one execution. | N/A | No | Label the attempt telemetry without guessing |
| Engine retry envelope: `task.attemptCount`, `task.policyId`, `task.failureClass`, `task.nextRetryAt` | Exactly one on a `task.release` that carries a retry decision. Acquisition, heartbeat, lease expiry, suspend, resume, halt, continue, and transport redelivery do not charge it. | Engine task record and acquire reply. | Yes | No. The count is exposed only through the existing attempt telemetry, and must not drive workflow branching. | Retain the application budget across workers |
| `Client.local()` application retry counter | One per application failure in the in-process run loop. | `Client.runLocal()` in the client process. | No replacement exists in the local backend. | No | Local telemetry and tests |
| Inline child retry counter | One per application failure in a `ctx.step` or `ctx.beginStep` child that has its own retry policy. | The child execution in `executeLocalChild()`. It is not stored in the parent worker's `attemptCounts` and is not sent to the engine. | No | No. A child context exposes the same field names and a `"worker-local"` scope. | Bound a local child independently of its parent |
| `RetryPolicy.maxAttempts`, `RetryPolicy.nextDelayMs(n)` | Configuration, not a counter. The worker passes `1` after the first charged failure. `maxAttempts` includes the initial execution. | Registered policy in worker or client memory. | Policy only, not its count | N/A | Bound application retries |
| Retry `policyId` | Nothing. Built-in policies derive it from configuration; a custom policy declares it explicitly. | Sent with each retry decision and retained by the engine. | Yes | N/A | Prove that a retained count belongs to the same policy |
| `task.version` (delivery identity, internal) | Each successful task acquisition, including lease handoff. | Engine task record. | Yes | Not exposed on `Context`. It is not an application attempt count. | Lease fencing and redelivery identity |
| `task.attempt` (engine delivery count) | First acquisition sets it to 1. The next acquisition after a release or lease expiry increments it. Suspend/resume and halt/continue keep it. | Engine task record and acquire response. | Yes | No. It is not exposed on `Context`, and it must not drive workflow branching. | Delivery and replacement telemetry |
| Worker `ttl` and `task.heartbeat` | No application counter. The worker sends a heartbeat every `max(1000, ttl / 2)` ms. A failed heartbeat is ignored. | Timer in the worker; lease in the engine. | Lease yes, timer no | N/A | Detect worker loss and renew a lease while the worker is alive |
| Engine execute redelivery | A release, lease expiry, or broker redelivery. | Engine and NATS. | Yes | N/A | Transport recovery and replacement |
| In-flight markers (`idempotent: false`) | One per attempt of a non-idempotent task. | Engine promises at `<task>.inflight.N`. | Yes | Indirectly, through replay | Detect an interrupted external effect, not a retry count |
| `Handle.result({ timeoutMs, signal, pollIntervalMs })` | Polls after each `pollIntervalMs` delay (default 500 ms) while waiting, up to the caller's wait budget. Default wait is 60 s. Transport failures do not end the wait early; expiry raises `ResultWaitTimeoutError`. | Caller process. | No | N/A | Wait for settlement without changing the run |
| `Client.connect(requestTimeoutMs)` | No counter. A deadline for one Connect HTTP request. Default is 30 s. | Connect transport. | The next request has a fresh deadline. | N/A | Bound a request. A timeout is infrastructure failure. |
| NATS request reply timeout | No counter. A 30 s deadline for one NATS request. | `NatsNetwork`. | The next request has a fresh deadline. | N/A | Bound transport waits |
| Engine discovery retry and timeout | `discoveryRetry` retries transient discovery failures. Defaults to three total attempts with 100 ms and 200 ms delays. `discoveryTimeoutMs` or `start({ timeoutMs })` bounds the whole operation. | Worker or client admission path. | No retained retry count | N/A | Bound capability discovery, separate from workflow retries |
| Promise/task `timeoutAt` | No counter. A durable deadline for the run or child. | Engine promise record. | Yes | Not exposed as an attempt value | Bound run lifetime |

## 1. Application retry budget

Pass a `RetryPolicy` when registering a function. The default is
`Exponential({ maxAttempts: 3 })`. `Never` permits one execution.

```ts
import { Exponential } from "@durable-nats/sdk";

worker.register("charge", charge, {
  retry: new Exponential({
    maxAttempts: 3,
    baseDelayMs: 100,
    maxDelayMs: 10_000,
    multiplier: 2,
    jitter: true,
  }),
});
```

After an application exception, the worker computes the next failure count and
calls `policy.nextDelayMs(failureCount)`. The count is 1 after the first
failure.

- `maxAttempts` includes the initial execution. With `maxAttempts: 3`, the
  first and second failures return delays and the third failure rejects the
  promise. The total number of executions across all workers is three when the
  run-wide capability is present, and three per worker when it is absent.
- For failure `n`, the exponential delay is
  `min(baseDelayMs * multiplier^(n-1), maxDelayMs)`. Jitter adds a uniform
  value in `[0, baseDelayMs]` before the final cap.
- With run-wide accounting the worker commits the failure with `task.release`
  and its `retry` decision, then stops. The engine schedules the next delivery
  from `retryAfter`; the worker does not sleep first. Without the capability the
  worker sleeps, releases without a decision, and the engine redelivers.
- On success or terminal rejection the worker forgets the count. Terminal
  rejection settles the promise as `rejected` with the last exception text;
  `handle.result()` rejects.

The worker-local counter is an unbounded map. Entries are removed on success,
terminal rejection, lease abandonment, acquisition of a missing task, decode
failure, or input-validation failure. There is no capacity eviction.

### Run-wide accounting

The engine advertises `task.retry_accounting.v1` in `engine.info`. The worker
resolves that capability once per start, on the first task. When it is present:

- the acquire reply carries `attemptCount`, `policyId`, `failureClass`, and
  `nextRetryAt` after the first charged failure;
- the worker uses `attemptCount` from that reply as the retry budget, including
  in a replacement worker;
- a retryable application failure is committed by `task.release` with
  `{ policyId, failureClass, retryAfter }`, and the engine increments
  `attemptCount` in the same write. Fractional policy delays are truncated to
  whole milliseconds and clamped to 0 through 31536000000;
- exhaustion stays in the SDK. Reaching the policy limit rejects the promise
  without sending another retry decision, so the engine never settles a run
  because a budget is spent.

Lease loss, worker loss, acquisition, heartbeat, suspend, resume, halt,
continue, transport redelivery, and retry-timer delivery do not charge the
budget.

### Retry policy identity

`policyId` identifies the budget owner so a replacement worker can prove that
it uses the same budget:

- `Exponential` derives it from `maxAttempts`, `baseDelayMs`, `maxDelayMs`,
  `multiplier`, and `jitter`.
- `Constant` derives it from `maxAttempts` and `delayMs`.
- `Never` uses `never`.
- A custom policy must declare `policyId` explicitly. Registration and worker
  construction reject a custom policy without one with
  `RetryPolicyConfigurationError`.

The SDK never derives a custom id from the constructor, object state, or
`nextDelayMs` source. Editing the policy implementation therefore cannot change
the id recorded by an in-flight run.

```ts
const retry: RetryPolicy = {
  policyId: "charge-v2",
  nextDelayMs: (attempt) => (attempt < 3 ? 100 * attempt : null),
};
```

Changing a built-in policy's configuration changes its id. A policy id is
non-empty, at most 256 UTF-8 bytes, and contains no null bytes.

### Failure classes

The retry decision carries one of the engine's six classes:

| SDK failure | Class |
| --- | --- |
| Ordinary application exception | `business` |
| `InfrastructureError`, `NetworkError`, or another infrastructure failure | `infrastructure` |
| `LeaseLostError` | `lease_loss` |
| `AbortError` | `cancellation` |
| `ResultWaitTimeoutError` or an error named `TimeoutError` | `timeout` |
| `InterruptedError`, whose external effect may have happened | `unknown_provider_outcome` |

Only the retry decision carries a class. The ordinary transport and lease
paths release without a decision and therefore never charge one.

### The budget does not survive replacement without the capability

When `task.retry_accounting.v1` is absent, the budget remains worker-local. If
worker one charges two failures and dies, worker two starts with
`retryAttempt === 0` and a full `maxAttempts` budget. A run can therefore
execute more application attempts than `maxAttempts` across workers. This is
the fallback contract, not durable accounting.

### Capability fallback

The worker resolves `engine.info` once per start. A missing capability, an
engine without discovery, or a custom transport that cannot be discovered uses
the worker-local path. In that path:

- the worker sends no `retry` object on `task.release`;
- `ctx.retryAttemptScope` and `worker.retryAccountingMode()` report
  `"worker-local"`;
- replacement starts a fresh budget.

`worker.retryAccountingMode()` reports `"run-wide"` only after the capability
has been observed. It never claims durability for the fallback.

### Retry policy mismatch

`RetryPolicyMismatchError` is the typed error for a retained policy id that
differs from the registered policy. The worker fails the run terminally
instead of executing under an incompatible budget:

- when the acquire reply already carries a different `policyId`, the handler
  is not invoked and the promise is rejected;
- when the engine answers a retry release with 409 and
  `data.code === "retry_policy_mismatch"`, the worker rejects the promise
  instead of retrying or swallowing the conflict.

The rejection value carries `workflow:error: retry_policy_mismatch`. Policy
migration is not provided. To change a policy mid-run, start a new run.

## 2. Transport recovery

A failed request is not charged to the application budget. TypeScript has no
`task.fence` operation; its lease operations are `task.acquire`,
`task.fulfill`, `task.suspend`, `task.release`, and `task.heartbeat`.

- A transport failure or 5xx during `task.acquire` leaves the task with the
  engine. The worker logs the failure and cannot release a lease it did not
  acquire.
- A transport failure or 5xx while loading the journal, accessing an
  in-flight marker, or executing a durable call releases the task without
  changing the counter.
- A transport failure or 5xx during `task.suspend` releases the task. A 409
  means another worker holds the lease, so the worker abandons without
  release or settlement. A 404 is treated as no longer awaiting. If the
  engine answers status 300 because a waited-on promise already settled, the
  worker replays immediately in the same delivery.
- A transport failure or 5xx during `task.fulfill` releases the task. A 409
  abandons it. A transport failure during `task.release` is swallowed and
  left to lease recovery.
- A failed `task.heartbeat` is ignored. The engine reclaims the lease when it
  expires.

These paths leave the counter unchanged. If earlier application failures were
already charged, that prior count remains; the infrastructure failure adds
nothing. A 4xx response is not reclassified as a transport failure. Lease
conflicts are handled separately, and other 4xx responses follow their
operation-specific error path without becoming application retry failures.

`Client.connect(requestTimeoutMs)` and the NATS reply timeout bound one
request. A timeout leaves a mutation outcome uncertain, so reconcile by
durable identity before retrying. `worker.start()` can reject when discovery
cannot reach an engine; a supervisor decides when to call `start()` again.

Transport recovery has no application retry counter. `Handle.result()` has a
separate caller-side wait and polling fallback that only waits for
settlement.

## 3. Replacement

When a worker dies or loses its lease, the engine delivers the task to
another worker. That worker rebuilds the journal by reading `<task>.0`,
`<task>.1`, and so on, then replays recorded outcomes. Journaled steps,
recorded time, randomness, UUIDs, external waits, and in-flight markers
survive.

With `task.retry_accounting.v1`, the acquire reply also carries the retained
retry envelope, so the replacement worker continues the same budget. Without
it, the application retry counter does not survive.

## Safe telemetry and branching

`ctx.retryAttempt` is for telemetry. It is 0 on the first execution and
increases only when an application failure is charged. Its meaning is labeled
by `ctx.retryAttemptScope`:

- `"run-wide"`: the retained engine count, including across replacement;
- `"worker-local"`: the count in this worker process, which a replacement
  restarts.

`worker.retryAttempt(taskId)` reads the same count outside workflow code.
`worker.retryAccountingMode()` reports the worker's current accounting mode.
`ctx.attempt` is a compatibility alias for the same value, not a delivery
count.

The engine-owned `task.attempt` is durable and survives worker replacement,
but it is still not an application retry budget. It is absent until the first
acquisition, starts at 1, and increases only when a new acquisition follows a
release or lease expiry. Suspension, resumption, halt, and continue do not
increase it. Read it from the task record or acquire response for telemetry
only. Never use it to choose steps, arguments, or return values.

None of the attempt values is safe for workflow branching. The determinism
linter reports direct reads of `ctx.retryAttempt` and `ctx.attempt` in
workflow bodies. If a telemetry read is intentional, opt out above the
function:

```ts
// durable-nats-allow-nondeterminism
function* workflow(ctx: Context) {
  metrics.observe(ctx.retryAttempt);
  // ...
}
```

The linter is syntactic. It does not follow helper functions, including a
helper in another module, and it does not track aliases, destructuring, or
computed property access. It also skips step callbacks because their outcomes
are journaled. Keep telemetry reads visible and do not branch on them.

The replay identity check can catch a changed step at the same journal
position. It cannot catch a branch that changes only unrecorded side effects
or a return value.

## Reconcile provider state before retrying

After an ambiguous failure of an external call, do not use an attempt counter
to guess whether the effect happened. Read the provider's state with a stable
key derived from durable workflow identity:

```ts
export async function chargeOnce(ctx: Context, orderId: string, key: string) {
  try {
    return await provider.charge(orderId, { idempotencyKey: key });
  } catch (error) {
    if (!(error instanceof TimeoutError)) throw error;
    const existing = await provider.lookup(key);
    if (existing !== undefined) return existing;
    throw error;
  }
}

export function* checkout(ctx: Context, orderId: string) {
  const key = `${ctx.corrId}/charge`;
  return yield* ctx.step(chargeOnce, orderId, key);
}
```

If the provider has no record, rethrow and let the application retry policy
decide. If it does, return the recorded result. The key must not depend on an
attempt counter.

Runnable source: [samples/retry-reconcile.ts](samples/retry-reconcile.ts).
