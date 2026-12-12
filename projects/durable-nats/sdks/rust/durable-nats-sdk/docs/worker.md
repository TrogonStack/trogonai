# Worker Reference

A worker is a process that registers named durable functions and polls the server for tasks to execute. The entry point is `Client::start()`.

## Registering functions

### `register` - default retry policy

```rust
use durable_nats_sdk::client::Client;
use durable_nats_sdk::codec;

let mut client = Client::local(); // or Client::connect(config).await?

client.register("process-order", |ctx, args| async move {
    let order_id: String = codec::decode(&args[0])?.unwrap_or_default();
    println!("attempt {}: processing {order_id}", ctx.attempt());
    Ok(codec::encode(&"done")?)
});
```

The closure signature must be `Fn(Context, Vec<Value>) -> impl Future<Output = Result<Value>> + Send`.

`args` contains the promise's `param` field as the first element (index 0). The SDK passes it verbatim from the server.

### `register_with_policy` - custom retry policy

```rust
use durable_nats_sdk::retry::RetryPolicy;

let policy = RetryPolicy {
    max_attempts: 5,
    base_delay_ms: 500,
    max_delay_ms: 10_000,
    multiplier: 2.0,
    policy_id: None,
};

client.register_with_policy("flaky-fn", |_ctx, _args| async move {
    Ok(codec::encode(&"ok")?)
}, policy);
```

### `register_with_options` - deployment version

Register one deployment version with `RegistrationOptions::version`:

```rust
use durable_nats_sdk::worker::RegistrationOptions;

client.register_with_options(
    "process-order",
    |_ctx, _args| async move { Ok(codec::encode(&"done")?) },
    RegistrationOptions::new().version("v2"),
);
```

A registration without `version` is the legacy function name. A worker that
registers only versioned functions does not subscribe to the legacy
`workers.<group>` subject. The tests
`version_only_worker_omits_the_legacy_subscription` and
`legacy_worker_completes_untagged_and_versioned_run_never_reaches_it` pin that
rule, and `version_only_worker_never_subscribes_legacy_subject` checks the
live subscription set.

Versions are opaque, case-sensitive tokens matching `[A-Za-z0-9_-]{1,64}`.
Registration validates the token immediately, so an invalid version cannot
reach delivery. `registration_validates_the_version_token_immediately` pins
that validation.

Several versions of one function may share a worker. Each versioned
registration subscribes to `workers.<group>.<version>` in queue group
`<function>.<version>`, while an explicitly registered legacy name keeps the
existing fan-out subscription. The tests
`mixed_registry_keeps_legacy_fanout_and_versioned_queue_groups` and
`versioned_subjects_and_queue_groups_follow_the_engine_derivation` pin those
derivations.

Registration is closed once the worker starts. The test
`registration_after_worker_start_is_rejected` pins that boundary.

A versioned worker announces its declaration once its subscriptions are
ready. A failed announce is logged and does not stop the worker. The test
`announce_is_sent_once_after_subscriptions_and_failure_does_not_stop_start`
pins both rules.

A worker with only legacy registrations keeps the legacy wire shape: it sends
no declaration on `task.acquire` and no announce. The tests
`legacy_only_worker_acquires_without_a_declaration` and
`legacy_only_worker_sends_no_announce` pin that rule.

## The `Context` argument

Every registered function receives a `Context` value. It is `Clone`-cheap (all heavy state is `Arc`-wrapped).

### `ctx.corr_id()` - task identity

```rust
let id: &str = ctx.corr_id();
// e.g. "order-ORD-999"
```

Returns the promise/task ID of the currently executing function. Use this to build child IDs or log context.

### `ctx.retry_attempt()`: application retry telemetry

```rust
let n: u32 = ctx.retry_attempt();
let scope = ctx.retry_attempt_scope();
// 0 on the first execution, then one per charged failure
```

`ctx.attempt()` is a documented alias for `ctx.retry_attempt()`. Both read the
same application failure count. With `task.retry_accounting.v1` the count is
engine-retained and a replacement continues it; otherwise it is worker-local
and a replacement starts at `0`. Transport failures, lease loss, suspension
and replay divergence do not increment it. Use it for telemetry only, never
for control flow. See
[Retry, recovery, and replacement](retries.md#safe-telemetry-and-branching).

### `ctx.get_dependency::<T>()` - dependency injection

```rust
let db: Option<&MyDb> = ctx.get_dependency::<MyDb>();
```

Returns a reference to a value previously registered with `client.insert_dependency(value)`. Returns `None` if the type has not been registered. See [Dependency injection](#dependency-injection) below.

### `ctx.step` - durable child call

```rust
let result = ctx.step("step-a", vec![codec::encode(&input)?]).await?;
```

See [docs/workflows.md](workflows.md) for full semantics.

### `ctx.rpc` - remote procedure call

```rust
let result = ctx.rpc("other-group/step-b", vec![]).await?;
```

Structurally identical to `ctx.step`. The routing difference (local vs. remote worker group) is handled by whether the function name is registered locally. If it is not in the local registry the parent task suspends and the server routes an execute message to the appropriate worker group.

### `ctx.sleep` - durable sleep

```rust
use std::time::Duration;
ctx.sleep(Duration::from_secs(30)).await?;
```

See [docs/workflows.md](workflows.md#durable-sleep).

### `ctx.detached` - fire-and-forget

```rust
let child_id: String = ctx.detached("notify-user", vec![codec::encode(&"ORD-999")?]).await?;
```

Returns the child promise ID. The parent does not await the child. See [docs/workflows.md](workflows.md#fire-and-forget-with-ctxdetached).

## Duplicate deliveries

The worker drops an `execute` message whose task id and version match a delivery it is already handling, so a message published twice acquires and runs the task once. A higher version is a new attempt and is not dropped. See [replay semantics](../../../../docs/replay-semantics.md#duplicate-deliveries).

## Heartbeat

The worker maintains a background heartbeat loop automatically. You do not need to manage it explicitly.

When the worker acquires a task, it records the `(task_id, version)` pair and starts a `tokio::spawn`-ed loop that sends a batched `task.heartbeat` message every `ttl / 2` milliseconds (minimum 500 ms). The loop stops when the task version is removed from the in-flight set (on fulfill, release, or suspend). Cleanup for an old version does not remove a newer acquisition of the same task id.

**Why this matters**: the server expires task leases after `ttl` milliseconds. If the worker crashes, the server eventually re-delivers the task to another worker. If the worker is still alive but slow, heartbeats keep the lease alive so the task is not re-delivered prematurely.

Configure the TTL when building `ClientConfig`:

```rust
use durable_nats_sdk::client::ClientConfig;

let config = ClientConfig::new("nats://127.0.0.1:4222")
    .ttl(30_000); // 30 seconds; heartbeat fires every 15 seconds
```

## Losing ownership

An engine started with `--task-execution-limit` can end one acquisition before
its lease expires. The task returns to pending and a replacement worker can
acquire it at a new version. The old worker is not notified directly:

- A heartbeat at or past the limit still receives `200` with an empty body.
  That reply does not prove the lease was renewed.
- A `task.fulfill`, `task.release`, or `task.suspend` from the old owner
  receives `409 conflict`. The worker stops the heartbeat for that task
  version only, does not retry the mutation, does not send another settlement
  or release for that version, does not run the handler again in that attempt,
  and does not report a success or charge an application failure. It logs one
  warning with the task id and version and leaves the task to its new owner.
  The record that suppresses a repeated warning holds 1,024 task versions and
  starts over when full, so it does not grow for the life of the worker.
- A `task.acquire` that loses a race receives `409`, runs no handler, and
  leaves the task alone.

A synthetic `409` on the batched `task.heartbeat` request is different because
the reply cannot identify which task was refused. The worker conservatively
stops every heartbeat in that batch and abandons those attempts, with one
warning per task version. A real engine heartbeat answers `200` even for a
stale item, so settlement conflicts are the normal fence signal.

A child `promise.settle` is not a task mutation. Settling an already settled
promise returns `200` with the first settlement and keeps idempotent replay
behavior. A task-scoped `409` cannot distinguish lost ownership from a promise
that is no longer pending, so the worker abandons in both cases. An
unrecognized reply is never treated as a known `409`.

The handler may already have run on both workers. The replacement's
settlement is the workflow result, and the old worker's late settlement cannot
change it. A step author must assume that side effects from the fenced attempt
may have happened, so external effects need an idempotency key or a
reconciliation path.

## Retry policy

`RetryPolicy` controls what happens when a registered function returns `Err(_)`.

```rust
use durable_nats_sdk::retry::RetryPolicy;

let policy = RetryPolicy {
    max_attempts: 3,       // total attempts including the first
    base_delay_ms: 1_000,  // initial delay in ms
    max_delay_ms: 30_000,  // upper bound on computed delay
    multiplier: 2.0,       // exponential backoff factor
    policy_id: None,       // optional explicit run-wide budget identity
};
```

For failure `n` (starting at 1), the delay is
`min(base * multiplier^(n-1), max) + uniform_jitter(0, base)`. The cap applies
before jitter, so a delay can exceed `max_delay_ms` by up to `base_delay_ms`.

Convenience constructors:

```rust
// Up to 3 attempts, 1 s base, 30 s max, factor 2 (this is the default).
let p = RetryPolicy::default_policy();

// No retries - any error is final.
let p = RetryPolicy::no_retry();
```

When the policy allows another execution, the worker releases the task. In
fallback mode it sleeps for the computed delay first. In run-wide mode it
sends the delay as `retryAfter` and the engine schedules the next delivery.

When the budget is exhausted, the worker calls `task.fulfill` with state
`rejected`, which settles the root promise as rejected. The budget is
run-wide only when `task.retry_accounting.v1` is available. See
[Retry, recovery, and replacement](retries.md) for the counter inventory,
transport recovery, replacement and safe telemetry.

## Starting the worker

```rust
// client.start() runs until the NATS subscription closes.
client.start().await?;
```

A version-only worker serves only the versions it registered. To serve both
legacy and versioned runs in one process, register the legacy name explicitly
alongside the versioned registrations.

Run it inside a `tokio::spawn` to keep the client available:

```rust
let workflows = client.workflows(); // retain before move
let handle = tokio::spawn(async move { client.start().await });
// ... start workflows, await results ...
handle.abort(); // stop the worker
```

### Engine capability admission

Worker startup performs no discovery by default, so workers remain compatible
with engines that predate `engine.info`.

Configure capabilities when the worker needs a stronger contract:

```rust
use durable_nats_sdk::engine::ENGINE_INFO_CAPABILITY;

let config = ClientConfig::new("nats://127.0.0.1:4222", "http://127.0.0.1:8080")
    .group("orders")
    .required_capabilities([ENGINE_INFO_CAPABILITY])
    .optional_capabilities(["engine.recovery.v1"]);

let client = Client::connect(config).await?;
client.start().await?;
```

The supported Rust worker capability sets are:

| Constant | Value |
|----------|-------|
| `RUST_WORKER_REQUIRED_CAPABILITIES` | empty |
| `RUST_WORKER_OPTIONAL_CAPABILITIES` | `engine.info.v1` |

These constants describe what the worker supports. They do not configure a
startup probe by themselves. A probe happens only when the caller supplies
`required_capabilities` or `optional_capabilities`.

When requirements are configured, `Worker::admit` runs before the NATS
connection, subscription, execute-message intake, or user handlers:

- A required capability that is absent returns `EngineIncompatible` with
  `missing_capabilities` and the responding `engine_info`. No subscription is
  created and no handler runs.
- A legacy engine with no discovery operation is also `EngineIncompatible`
  when a required capability is configured.
- An absent optional capability is recorded by
  `missing_optional_capabilities()` and does not block startup. An optional-only
  legacy engine is tolerated.
- A timeout, 408, 429, 5xx, or transport failure returns
  `EngineUnavailable`, even for optional-only requirements. Permission
  failures remain `ServerError`. Optional means the capability may be absent,
  not that transport or access failures are hidden.

Direct `Worker` users can call `admit().await?` before `start()` and call it
again after a transient failure. Worker and client startup methods borrow
their receiver, so a supervisor can retry the same worker or client after a
transient admission failure.

Discovery observes only the responding engine instance. Use
`engine_info()` on a direct worker or `Client::engine_info()` to inspect the
response after admission.

## Stopping cleanly

Use `client.max_concurrency(n)?` before starting when the process needs a bound
on active handlers. Deliveries beyond the bound wait for a local concurrency
permit before they can acquire a task lease.

Use `Client::start_until` for graceful shutdown. Resolve its shutdown future to
stop intake, then wait for admitted handlers to finish before returning.

Use `Client::start_until_with_deadline` when shutdown must be bounded. A
`WorkerStopResult::Deadline` aborts remaining handlers and reports their count.
Treat every such task outcome as unknown until its durable task identity and
external-effect receipt are reconciled.

See [Worker readiness and reconnect](readiness.md) for the readiness states,
liveness request, reconnect rule, connection ownership, and option
precedence. See [Resource bounds for finished runs](resource-bounds.md) for
the measured worker, heartbeat, timer, subscription, and cleanup counts.

### What shutdown does to each delivery

A delivery passes through three stages: it is received from the worker
subscription, admitted when the worker acquires its task lease, and executed
by the registered handler. Shutdown draws the ownership line at lease
acquisition.

- A delivery that has been received but has not acquired its lease when
  shutdown begins is left untouched. This includes work queued behind a
  `max_concurrency` permit and deliveries that arrive after the shutdown
  signal. The worker does not acquire the lease, does not call the handler,
  and does not settle or release the task. The delivery remains eligible for
  another worker in the group.
- A delivery whose lease was acquired before shutdown is admitted work. Its
  handler runs to completion and settles normally when it finishes inside the
  drain window. `start_until` waits without a deadline. With
  `start_until_with_deadline`, a `WorkerStopResult::Deadline { active_handlers }`
  means the remaining admitted handlers were aborted and their outcomes are
  explicitly unknown. Their leases stay held until the server's TTL expires,
  after which the task can be delivered to another worker.
- Heartbeats stop with the worker. Shutdown waits for any in-flight heartbeat
  request to finish or cancel before returning.

After a successful stop, an old delivery cannot invoke a handler and the
worker sends no further heartbeats.

### Forced exit

An abrupt exit, such as a crash or a cancelled worker task, runs no cleanup.
The worker's heartbeat loop stops with its future, but leases it already
acquired stay held until the server's TTL expires. The server then returns the
task to `pending` and publishes it to the worker group again. A replacement
worker in the same group can acquire and complete it. Because the abandoned
handler may have produced external effects before the exit, use idempotency
keys or `RegistrationOptions::not_idempotent()` and reconcile by durable task
identity.

The ignored lifecycle regression
`start_until_with_deadline_reports_unknown_active_handlers` exercises execute
intake over a real NATS connection and verifies that the retained local task
remains pending after the forced drain. It starts a disposable JetStream
broker through the shared live harness. Set `DURABLE_NATS_LIVE_REQUIRED=1` to
turn a missing container runtime into a failure instead of a skip, or set
`DURABLE_NATS_LIVE_NATS_URL` to an isolated JetStream broker to run without
allocating a Docker network. The fixture does not establish a real
engine-side fulfillment or provider-effect receipt, so those downstream
reconciliation cases remain deployment evidence.

```rust
let shutdown = std::sync::Arc::new(tokio::sync::Notify::new());
let signal = shutdown.clone();
let worker = tokio::spawn(async move { client.start_until(signal.notified()).await });
// ... request shutdown ...
shutdown.notify_one();
worker.await??;
```

## Dependency injection

Register typed values before calling `start`:

```rust
struct Database { /* ... */ }

let mut client = Client::connect(config).await?;
client.insert_dependency(Database { /* ... */ });

client.register("query", |ctx, args| async move {
    let db = ctx.get_dependency::<Database>().expect("db not injected");
    // ...
    Ok(codec::encode(&"result")?)
});

client.start().await?;
```

> Note: `insert_dependency` must be called before `start()`. Calling it after the `Arc<DependencyMap>` has been cloned (which happens internally when the worker spawns tasks) will panic.

## The `#[function]` proc-macro

The `durable-nats-macros` crate provides an attribute macro that removes the manual `codec::encode` / `codec::decode` boilerplate.

**Before** (raw SDK signature):

```rust
client.register("add", |_ctx, args| async move {
    let x: i32 = codec::decode(&args[0])?.unwrap_or(0);
    let y: i32 = codec::decode(&args[1])?.unwrap_or(0);
    Ok(codec::encode(&(x + y))?)
});
```

**After** (with `#[function]`):

```rust
use durable_nats_macros::function;
use durable_nats_sdk::context::Context;
use durable_nats_sdk::error::Result;

#[function]
async fn add(_ctx: Context, x: i32, y: i32) -> Result<i32> {
    Ok(x + y)
}

// Register by passing the generated wrapper directly.
client.register("add", add);
```

The macro:
1. Generates a private inner function preserving the original typed signature.
2. Generates a public wrapper with signature `async fn add(ctx: Context, args: Vec<Value>) -> Result<Value>` that decodes arguments from `args[i]` using `codec::decode` and encodes the return value using `codec::encode`.

The macro also lints the body for direct nondeterministic calls (clock, randomness, environment, filesystem, network, sleeping) and warns with the `ctx` replacement. Silence it for one function with `#[function(allow_nondeterminism)]`. See [Determinism lint](workflows.md#determinism-lint).

Malformed or missing typed arguments return a terminal `ClientError` from the
generated wrapper. The worker can therefore reject the task while releasing
the acquired lease, and the wrapper does not panic on wire input.

## Wire protocol details for workers

When the server has a task ready for a worker group, it publishes an execute message to the NATS subject `workers.<group>`:

```json
{
  "kind": "execute",
  "data": { "task": { "id": "<promise-id>", "version": 0 } }
}
```

The worker subscribes to `workers.<group>` via `async_nats::Client::subscribe`. The function name is looked up from the promise tags:

1. `workflow:fn` tag - explicit logical function name (preferred).
2. `workflow:target` tag - fallback (for backwards compatibility).
3. The promise ID itself - last resort.

When creating a promise that a worker should execute, always set both tags:

```rust
CreateOptions::new("my-task-1", i64::MAX)
    .tag("workflow:target", "nats://workers.my-workers")  // routes the execute message
    .tag("workflow:fn", "my-function-name")               // looked up in the registry
```
