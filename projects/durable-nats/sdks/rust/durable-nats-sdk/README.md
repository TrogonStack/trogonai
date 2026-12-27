# durable-nats-sdk

Rust client SDK for the `durable-nats` durable execution server: start and await workflow instances, register durable workflow functions, and schedule cron-driven executions - all over NATS.

## 30-second hello world

```rust
use durable_nats_sdk::client::Client;
use durable_nats_sdk::codec;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // In-process backend - no NATS or Docker needed.
    let mut client = Client::local();

    // Register a durable function.
    client.register("greet", |_ctx, args| async move {
        let name: String = codec::decode(&args[0])?.unwrap_or_default();
        Ok(codec::encode(&format!("hello, {name}!"))?)
    });

    // Start a workflow instance and await its result.
    let handle = client
        .workflows()
        .start("greet-1", "greet", &"world")
        .await?;

    // Resolve it manually (the worker loop would do this automatically).
    client
        .promises()
        .resolve("greet-1", codec::encode(&"hello, world!")?)
        .await?;

    let result = handle.await_result().await?;
    let msg: String = codec::decode(&result)?.unwrap_or_default();
    println!("{msg}"); // hello, world!
    Ok(())
}
```

For a full worker that drives the execution automatically, call `client.start().await` instead of resolving promises manually. See [docs/getting-started.md](docs/getting-started.md).

## Features

- [x] Coroutine engine with deterministic replay (`ctx.step`, `ctx.sleep`, `ctx.rpc`, `ctx.detached`)
- [x] Recorded `ctx.now()`, `ctx.random()` and `ctx.uuid()` so replay sees the same clock, randomness and UUIDs
- [x] Compile-time warnings for nondeterministic calls inside `#[function]` bodies, with a per-function opt-out
- [x] Exponential-backoff retry with per-function `RetryPolicy`
- [x] Automatic heartbeat loop (renews task lease at `ttl/2` ms cadence)
- [x] Cron schedules (`ScheduleClient::create` with promise-ID templates)
- [x] Durable signal inbox (`SignalClient` send, receive, bind, receipt, close)
- [x] Encryption hook (`Encryptor` trait on `JsonCodec`)
- [x] Push-based result delivery via `Handle::await_result_with_listener`
- [x] In-process `LocalNetwork` for unit tests without Docker
- [x] Instance-scoped engine discovery and opt-in worker capability admission
- [x] `#[function]` proc-macro for typed argument decoding (see `durable-nats-macros`)

## Durable objects

An object stores state under the client origin, definition name and key.
This example uses an in-memory client. For durable storage, bind the same
definition to a client connected to an engine with `object.state.v1`.

```rust
use durable_nats_sdk::{Client, ObjectContext, ObjectDefinition};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Account {
    balance: i64,
}

fn deposit(ctx: ObjectContext<'_, Account>, amount: i64) -> durable_nats_sdk::Result<i64> {
    ctx.state.balance += amount;
    Ok(ctx.state.balance)
}

#[tokio::main]
async fn main() -> durable_nats_sdk::Result<()> {
    let client = Client::local();
    let account = ObjectDefinition::new("account", Account { balance: 0 })?;
    let alice = client.object(&account, "alice")?;
    assert_eq!(alice.call("deposit", 10, Some("payment-1"), deposit).await?, 10);
    assert_eq!(alice.call("deposit", 5, Some("payment-2"), deposit).await?, 15);
    assert_eq!(alice.call("deposit", 10, Some("payment-1"), deposit).await?, 10);
    assert_eq!(alice.view(|ctx| ctx.state.balance).await?, 15);
    Ok(())
}
```

A view reads a fresh snapshot without writing. An optimistic handler may run up to eight
times if another client commits first. Keep it synchronous and free of external
effects. An error discards the attempted state. The SDK reports
`ClientError::ObjectContention` after repeated conflicts and leaves ambiguous
transport failures to the caller.

Use a stable method name and command ID to recover the original return value
after a lost reply. A conflicting method or input returns
`ClientError::ObjectCommandConflict`. Use `call_no_input` for an omitted
argument. Passing `()` to `call` instead gives the command an explicit JSON
null argument. Pass `None` as the command ID to skip receipt storage.

Object state and retained results use unpadded base64url JSON on both NATS
and Connect. Use types that round-trip through JSON. Protected clients cannot
bind objects. See the [object contract](../../../docs/durable-objects.md)
for receipt retention, storage limits and deployment requirements.

### Run an exclusive turn

Exclusive calls require an engine with `object.turn.fifo.v1`. Check
`client.engine_info().await?.supports(OBJECT_TURN_FIFO_CAPABILITY)` before
using them. The SDK never falls back to unordered acquisition. This example
uses the account and `deposit` function above.

```rust
let balance = alice.call_exclusive(
    "deposit", 2_i64, Some("payment-3"),
    async |ctx, amount| deposit(ctx, amount),
).await?;
assert_eq!(balance, 17);
```

Use `call_exclusive_no_input` to omit an argument. Both methods accept
async functions and closures. For each origin, object name and key, the
engine admits calls in the order it accepts them into the queue. Other
keys proceed independently. The SDK reads state and checks command receipts
only after acquiring a lease. It invokes a new handler at most once per call.

Views see the last committed state. A competing optimistic write returns
`ClientError::ObjectTurnBusy` while a lease, live waiter or accepted
actor call reserves the key. Each live call has a fresh queue entry, even
when retrying the same command ID.
The SDK polls every 50 ms while waiting and tries to withdraw a cancelled or
timed-out call. Abandoned entries expire after five seconds without a refresh.
If the SDK loses its place it returns `ClientError::ObjectTurnLost`. A new
invocation joins the back of the queue.

The default acquisition timeout is 60 seconds. A timeout returns
`ClientError::ObjectTurnTimeout`. The SDK renews a 30-second lease while
reading state and running the handler. Set your own
limits with `handle.with_turn_options(ObjectTurnOptions { lease, wait_timeout })?`
using `std::time::Duration`. The lease must be 1,000 to 300,000 whole milliseconds.
The SDK schedules renewal after one third of the remaining lease time. Keep the Tokio
executor responsive so renewal can run.

The server checks the lease and releases it atomically with a successful
write. Losing the lease also returns `ClientError::ObjectTurnLost`.
Handler errors, dropped calls and panics trigger a best-effort release.
Expiry permits another caller to proceed after a crash. A paused process
can resume after losing ownership, so give external operations their own
idempotency keys. Reuse the original command ID and input to recover a
committed result after an ambiguous transport failure.

### Submit a call that survives the caller

Use `object.invoke.v1` for work a replacement worker should finish. The
engine accepts a method, input and invocation ID even when every worker is
offline. A worker pulls the first eligible call for a registered method.
Live turns and accepted calls share per-key FIFO order. An accepted call
keeps its place across retries, including while no compatible worker is
available.

```rust
use durable_nats_sdk::{ActorStatus, Client, ObjectDefinition, OBJECT_INVOKE_CAPABILITY};

#[tokio::main]
async fn main() -> durable_nats_sdk::Result<()> {
    let client = Client::local();
    assert!(client.engine_info().await?.supports(OBJECT_INVOKE_CAPABILITY));
    let actor = client.actor("counter", "alice")?;
    let pending = actor.submit("add", "payment-1", 5_i64).await?;
    assert_eq!(pending.status, ActorStatus::Queued);

    let counter = ObjectDefinition::new("counter", 0_i64)?;
    let mut worker = client.actor_worker(&counter)?;
    worker.register("add", |ctx, amount: i64| Box::pin(async move {
        if ctx.invocation().progress.is_none() {
            ctx.state += amount;
            ctx.checkpoint("added").await?;
        }
        Ok(ctx.state)
    }))?;
    worker.run_once().await?;

    let done = actor.get("payment-1").await?;
    assert_eq!(done.status, ActorStatus::Succeeded);
    assert_eq!(done.result, Some(serde_json::json!(5)));
    Ok(())
}
```

The example shares one in-memory client. For recovery across processes, use
NATS or Connect clients pointing at the same engine and origin. Keep the
name, key and invocation ID to call `get` or `cancel` later. If a reply is
lost, query the invocation or submit it again with the same method, encoded
input and retry limit. A mismatch returns `ClientError::ActorInvocationConflict`.
The SDK sorts input object keys and uses unpadded base64url UTF-8 JSON.
Preserve numeric spelling across SDKs. For example, `1` and `1.0` can encode
differently. Protected clients cannot bind actors or workers.

`run_once` returns the invocation after one attempt or `None` when idle.
Use `worker.run().await?` to poll continuously. Drop that future to stop.
Run multiple workers for concurrent keys. Workers renew their 30-second
lease while handling calls. Configure it with `worker.with_lease(duration)?`
using 1,000 to 300,000 whole milliseconds. If ownership is lost, the engine
rejects the old worker's writes.

Each attempt starts at handler entry. `ctx.invocation()` exposes the ID,
attempt and last progress. A checkpoint publishes the draft state and
progress together while retaining the turn. Views see the committed state.
Completion stores the final state and result together. Use a separate
idempotency key per external effect, since a crash can occur between the
effect and its checkpoint.

An error or expired lease retries the same invocation up to three total
attempts. Set a limit from 1 to 100 with
`actor.submit_with_max_attempts(method, id, input, limit)`. Return
`Err(ClientError::ActorTerminal)` to fail immediately. `actor.cancel(id)`
can cancel queued or running work. Failure and cancellation free the key
and keep previously committed checkpoints.

### Coordinate an actor with other workers

Use `object.coordination.v1` for
[child waits, ordered instructions and queue inspection](../../../docs/durable-actors.md#compose-actor-work-with-other-durable-operations).
Inside a handler, submit the child with a stable ID on a different actor
key and propagate `ctx.wait_for_child(&child).await?`. If the child is
still running, the parent releases its lease and keeps its place in line.
Repeat the submission and wait on re-entry, then check the returned
`ActorStatus` before using the result.

Before sending ordered instructions, deploy handlers that call
`ctx.read_steering()` on every worker that can claim the method. The engine
can accept an instruction even if a legacy handler takes the next turn.
That handler gets `steering_pending` on completion and blocks the queue
until the lease expires.

Send `actor.enqueue_instruction("payment-1", "currency", "USD").await?`
with a unique ID per instruction. Apply `ctx.read_steering().await?` in
order and checkpoint the resulting state. A replacement receives any
instructions left uncommitted. Use `steer` for a single replaceable value
on the next claim. To inspect queue metadata, start with
`actor.inspect(0, 50).await?` and pass each `next_sequence` as the cursor
until it is `None`.

## Engine discovery and worker admission

`client.engine_info().await?` returns the capability contract of the engine
instance that answers, including `scope = "responding_instance"`. The
supported Rust client and worker require no capabilities for normal operation
and treat `engine.info.v1` as optional.

Configure `ClientConfig::required_capabilities` or
`ClientConfig::optional_capabilities` to gate worker startup before NATS
subscription and handlers. Missing required capabilities return
`EngineIncompatible`; transient discovery failures return
`EngineUnavailable` and are retryable. See [docs/worker.md](docs/worker.md#engine-capability-admission).

## Durable run cancellation

`client.cancellations()` returns a `CancellationClient`. A cancel request
settles a pending run as `rejected_canceled` and returns the cancellation
record, the root promise, and whether this call created the record.

```rust
use durable_nats_sdk::cancellation::{CancelOptions, ReconcileOptions, ReconcileOutcome};

# async fn cancel_example(client: &durable_nats_sdk::Client, run_id: &str) -> durable_nats_sdk::Result<()> {
let canceled = client
    .cancellations()
    .cancel(
        run_id,
        CancelOptions::new("operator")
            .detail("stop this run")
            .requester("operator"),
    )
    .await?;

assert!(canceled.created);
let retained = client.cancellations().get(run_id).await?;
assert_eq!(retained.cancellation.cancel_id, canceled.cancellation.cancel_id);

let reconciled = client
    .cancellations()
    .reconcile(
        run_id,
        ReconcileOptions::new(ReconcileOutcome::NoEffect, "provider has no charge"),
    )
    .await?;
assert_eq!(reconciled.cancellation.effect.certainty, durable_nats_sdk::cancellation::EffectCertainty::None);
# Ok(())
# }
```

The reason envelope version is always `1`. When `CancelOptions::cancel_id` is
omitted, the SDK generates one for the call and reuses it on every retry of
that call. A retry with the same cancel id and intent returns the retained
record with `created = false`; a different intent returns
`ClientError::CancelIdConflict` with the retained record. The client has no
public acknowledgement operation: acknowledgement belongs to the worker.

`winner` tells the caller which write committed first. `canceled` means the
cancel won; `completed_before_cancel` means completion retained the run state.
`stage` is `accepted`, `worker_observed`, `acknowledged`, or `reconciled`.
`effect.certainty` is `none`, `completed`, or `unknown`. A canceled promise
does not prove that an external effect did not happen. Reconcile the effect
when the certainty is `unknown`.

A handler observes cancellation through its context:

```rust
use durable_nats_sdk::cancellation::{CancelEffect, EffectCertainty};
use durable_nats_sdk::context::Context;
use durable_nats_sdk::error::Result;
use durable_nats_sdk::wire::Value;

async fn handler(ctx: Context) -> Result<Value> {
    ctx.on_cleanup(|| async {
        Ok::<_, String>(CancelEffect::new(
            EffectCertainty::Completed,
            "provider receipt 7",
        ))
    })?;

    let _signal = ctx.cancellation();
    if ctx.is_canceled() {
        ctx.now().await?;
    }
    Ok(Value::default())
}
```

The worker marks the context when a heartbeat notice names its run lease, or
when a late lease-loss read finds the matching cancellation. The next durable
context operation then fails with `ClientError::RunCanceled` before writing.
A `parent_canceled` child-create refusal is the same observation.

One execution may register one cleanup hook with `Context::on_cleanup`. The
hook starts on observation, runs at most once, and is bounded by
`ClientConfig::cleanup_timeout`, default 10 seconds. A hook can return
`CancelEffect` as evidence. The worker acknowledges with cleanup outcome
`completed`, `failed`, `timed_out`, or `skipped`; a missing hook is `skipped`.
A failed or timed-out hook never changes the run's terminal state.

Normal children created by the SDK carry `workflow:parent`. Detached children
carry `workflow:scope = global`. In-flight and version markers keep their
existing id-pattern ownership.

### Cancellation rules and their tests

| Rule | Test |
|------|------|
| Cancel requests always encode reason version 1. | `cancel_wire_vectors_match_the_sdk_request_encoding` |
| Every client operation uses its documented request kind and body. | `cancellation_client_uses_the_documented_operations_and_bodies` |
| A generated cancel id is reused on every retry of one call. | `cancel_generates_one_cancel_id_and_reuses_it_for_every_retry` |
| Cancel refusals are typed on both request transports. | `cancel_refusals_map_to_typed_errors_with_retained_records`, `every_fixture_entry_matches_the_decision_table_on_http` |
| The local backend reports cancellation as unsupported. | `local_cancel_is_a_typed_unsupported_operation` |
| A never-acquired cancel is accepted and idempotent. | `cancel_never_acquired_run_is_idempotent_and_conflicts` |
| Completion before cancel keeps the retained resolved state. | `cancel_after_completion_records_completed_before_cancel` |
| Reconcile outcomes set the effect certainty and conflict on a different body. | `reconcile_records_effect_outcomes_and_conflicts` |
| A heartbeat notice sets the context flag and gates every durable operation. | `cancellation_flag_signal_and_every_context_operation_are_gated` |
| A heartbeat notice only affects the matching pid and lease version. | `heartbeat_notice_requires_matching_pid_and_version` |
| A fenced child create names the canceled parent and the next operation is run-canceled. | `late_child_create_is_fenced_with_typed_parent_canceled` |
| A parent-canceled child write also observes cancellation for the next operation. | `parent_canceled_child_create_observes_cancellation_for_the_next_operation` |
| Cleanup outcomes and hook evidence reach the acknowledgement. | `cleanup_hook_outcomes_are_recorded_without_changing_the_run_state` |
| A second cleanup hook is refused. | `second_cleanup_hook_is_refused_for_one_execution` |
| The cleanup timeout defaults to ten seconds. | `cleanup_timeout_defaults_to_ten_seconds` |
| Acknowledgement retries keep the identical body and cleanup runs once. | `ack_retries_the_identical_body_and_runs_cleanup_once` |
| A completion that loses its lease discovers a matching cancellation. | `late_completion_discovers_cancellation_and_acknowledges_once` |
| A suspension that loses its lease discovers a matching cancellation. | `suspension_lease_loss_discovers_matching_cancellation` |
| A completion-first record does not trigger late discovery. | `completed_before_cancel_does_not_trigger_late_discovery` |
| Normal children carry the parent tag and detached children do not. | `every_normal_context_child_path_carries_the_parent_tag` |
| A canceled run can still have an unknown external effect. | `canceled_run_with_a_pending_effect_reports_unknown_certainty` |

## Companion crate

`durable-nats-macros` provides the `#[function]` attribute macro that transforms a typed `async fn` into the raw `(Context, Vec<Value>) -> Result<Value>` signature the SDK expects. See [docs/worker.md](docs/worker.md#the-function-proc-macro).

## Documentation

| File | Content |
|------|---------|
| [docs/getting-started.md](docs/getting-started.md) | Install, first example, NATS-backed path |
| [docs/client.md](docs/client.md) | Promise and schedule client reference |
| [docs/signals.md](docs/signals.md) | Durable signal inbox, receipts, rollover, and errors |
| [docs/worker.md](docs/worker.md) | Registering functions, retry, heartbeat, dependency injection |
| [docs/readiness.md](docs/readiness.md) | Worker readiness, liveness, reconnect, connection ownership |
| [docs/resource-bounds.md](docs/resource-bounds.md) | SDK resource counters, plateaus, cleanup bounds, and what is not proven |
| [docs/retries.md](docs/retries.md) | Retry budget, transport recovery, replacement, safe telemetry |
| [docs/outages.md](docs/outages.md) | Outage traffic bounds, diagnostics, caller waits |
| [docs/errors.md](docs/errors.md) | Error decisions, safe next actions, unrecognized replies |
| [docs/payload-limits.md](docs/payload-limits.md) | Transport and state payload limits, typed refusal, worker settlement |
| [docs/payload-protection.md](docs/payload-protection.md) | Protected payload configuration, key rotation, signals, and typed errors |
| [docs/workflows.md](docs/workflows.md) | Durable workflow patterns: step, sleep, rpc, detached, replay |
| [docs/determinism.md](docs/determinism.md) | Recorded values, ambient reads, child workflows and replay races |
| [docs/testing.md](docs/testing.md) | Unit testing with `LocalNetwork` and `MockClock` |
| [docs/live-tests.md](docs/live-tests.md) | Live broker and engine tests, ownership, cleanup, and profiles |
| [docs/operational-events.md](docs/operational-events.md) | Worker event inventory, observer isolation, delivery bounds |
| [docs/debugging.md](docs/debugging.md) | Replaying a stored run against patched code |
| [docs/api.md](docs/api.md) | Full public API reference |
