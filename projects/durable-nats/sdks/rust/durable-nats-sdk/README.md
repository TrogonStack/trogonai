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
