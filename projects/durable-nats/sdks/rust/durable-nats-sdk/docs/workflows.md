# Durable Workflow Patterns

A durable workflow is an ordinary Rust `async fn` registered with `Client::register`. The SDK makes its execution durable by:

1. Assigning deterministic child IDs to every `ctx.step` / `ctx.sleep` / `ctx.rpc` / `ctx.detached` call.
2. Persisting the result of each child step as a promise on the server.
3. On resume (after a worker crash or explicit suspension), pre-loading the child promises (settled and pending) into an `EffectsCache` and replaying the function from the top, returning cached values instantly for already-settled steps, checking that every call matches the child stored for it, and continuing from the first un-settled step.

## Sequential `ctx.step`

`ctx.step(fn_name, args)` is the core primitive. It schedules a named child function and durably awaits its result.

```rust
client.register("workflow", |ctx, args| async move {
    // Step 1: call "fetch-data" and wait for it to complete.
    let raw = ctx.step("fetch-data", vec![args[0].clone()]).await?;

    // Step 2: call "process" with the result of step 1.
    let processed = ctx.step("process", vec![raw]).await?;

    // Step 3: call "store" with the processed value.
    let stored = ctx.step("store", vec![processed]).await?;

    Ok(stored)
});
```

Each call to `ctx.step` is assigned a child ID `<parent_id>/<seq>` where `seq` is incremented in the order the calls are made:
- Step 1 child ID: `<parent>/0`
- Step 2 child ID: `<parent>/1`
- Step 3 child ID: `<parent>/2`

**Replay behaviour**: when the workflow resumes after a crash, the engine calls `promise.get` for `<parent>/0`, `<parent>/1`, ... until it receives a 404. Every promise found, settled or pending, is placed in the `EffectsCache`, and the number found is the journal length. When the function body runs again, each `ctx.step` checks the cache first. The call must match the stored child (see [Divergence](#divergence-and-changing-code)). If the child is already settled, the cached value is returned immediately without network I/O or re-execution of the child.

This means the function body runs from the top on every resume - avoid non-idempotent side effects (logging is fine; charging a credit card is not) in the workflow body itself. Put side-effectful logic inside the named child functions.

## Local vs remote (`step` vs `rpc`)

`ctx.rpc` is structurally identical to `ctx.step`. The routing difference is determined by whether `fn_name` is in the worker's local registry:

- **Local (in registry)**: the child function is executed inline in the same process. The result is settled on the server and the parent continues.
- **Remote (not in registry)**: the parent task is suspended. The server routes an execute message to whichever worker group handles the function name. The parent is resumed when the child promise settles.

```rust
// Inline execution (locally registered).
let a = ctx.step("local-step", vec![]).await?;

// Remote execution (different worker group handles "remote-step").
// ctx.rpc and ctx.step behave identically at the API level.
let b = ctx.rpc("remote-step", vec![]).await?;
```

Use `ctx.step` when calling functions in the same worker group. Use `ctx.rpc` as a semantic marker that the call crosses a service boundary, though both compile to identical code.

## Durable sleep

`ctx.sleep(duration)` creates a timer promise tagged `workflow:timer=true` with `timeoutAt = now + duration`. The server automatically resolves timer promises when their timeout elapses. The parent task suspends until then.

```rust
use std::time::Duration;

client.register("delayed-send", |ctx, args| async move {
    // Durable: if the worker crashes mid-sleep, the timer promise remains on
    // the server. When the worker resumes, the replay path sees the timer
    // already settled and skips the sleep immediately.
    ctx.sleep(Duration::from_secs(60)).await?;

    let recipient: String = codec::decode(&args[0])?.unwrap_or_default();
    ctx.step("send-notification", vec![codec::encode(&recipient)?]).await?;

    Ok(codec::encode(&"sent")?)
});
```

**Important**: `ctx.sleep` assigns a child ID from the sequencer, so it counts as one step. A sleep at position 1 in source code gets child ID `<parent>/1`. On replay, if the timer promise is already settled, the sleep returns immediately without waiting.

Timer promises use the `workflow:timer=true` tag. The `LocalNetwork` backend resolves timer promises whose `timeoutAt` is in the past at promise-creation time, and fires a background task for future timers. When using a real server, the server's own timer engine handles expiry.

## Recorded time, randomness, and UUIDs

A workflow body must not read the clock, a random source, or a UUID generator directly, because a replay would see different values. `ctx.now()`, `ctx.random()` and `ctx.uuid()` record the value in the journal instead:

```rust
let started = ctx.now().await?;        // EpochMillis
let jitter = ctx.random().await?;      // UnitInterval, a float in [0, 1)
let operation = ctx.uuid().await?;     // Uuid, a canonical lowercase v4 string
ctx.sleep(Duration::from_millis((jitter.as_f64() * 1000.0) as u64)).await?;
```

Each call claims the next sequence number and is journaled as an ordinary child promise at `<parent>/<seq>`, created and resolved inline by the calling worker in the same attempt (no task, no routing). Its identity tag `workflow:fn` is the reserved name `durable-nats:now`, `durable-nats:random`, or `durable-nats:uuid`, so the identity check applies: replacing a `ctx.now()` with a `ctx.step(..)` at the same position is reported as `ClientError::Nondeterminism`, exactly as for any other swap.

On replay the stored value is returned. The first run returns the value as decoded from the journal, so both paths agree even where a float does not survive a JSON round trip bit for bit. The replay debugger returns a stored value and reports a missing one as `NewEffect`. User functions cannot be registered under a name starting with `durable-nats:`. See the [determinism guide](determinism.md) for ambient reads, child workflows and racing executions.

Adding a `ctx.now()` to existing code shifts the sequence numbers of every later call, like any other new call; guard it with `ctx.version`.

## Determinism lint

`#[function]` warns at compile time about direct nondeterministic calls in the function body and names the `ctx` replacement:

| Call | Use instead |
|---|---|
| `SystemTime::now`, `Instant::now`, `Utc::now`, `Local::now` | `ctx.now()` |
| `rand::*`, `thread_rng`, `fastrand::*` | `ctx.random()` |
| `Uuid::new_v4` and other time or random UUID constructors | `ctx.uuid()` |
| `thread::sleep`, `time::sleep`, `time::sleep_until` | `ctx.sleep(duration)` |
| `env::var`, `env::vars` | an argument, or a read inside a `ctx.step` |
| `std::fs::*`, `tokio::fs::*`, `fs::*` | a `ctx.step` that performs it |
| `reqwest::*` | a `ctx.step` that performs it |

It is a warning, never an error, and it is silenced per function:

```rust
#[function(allow_nondeterminism)]
async fn reads_a_file(ctx: Context) -> Result<String> { /* ... */ }
```

How it works and what it does not cover:

- The lint matches the tokens of the body by path suffix, so `std::time::SystemTime::now()` and `SystemTime::now()` are both found, including inside nested blocks and macro arguments. It does not resolve `use` aliases and does not follow calls into other functions.
- Workflow bodies are identified by the `#[function]` macro. Closures passed straight to `register` are not linted.
- Stable Rust has no warning API for procedural macros. Each hit emits a call to a `#[deprecated]` item spanned at the offending path, so the compiler reports it as a `deprecated` lint. `#[deny(deprecated)]` turns the findings into errors, and `#[allow(deprecated)]` on the surrounding module silences them.

## Fire-and-forget with `ctx.detached`

`ctx.detached(fn_name, args)` creates a child promise and a task for it but does **not** await the result or suspend the parent.

```rust
client.register("place-order", |ctx, args| async move {
    let order_id: String = codec::decode(&args[0])?.unwrap_or_default();

    // Fire notifications without waiting.
    let notif_id = ctx.detached("send-email", vec![args[0].clone()]).await?;
    println!("notification task created: {notif_id}");

    // Continue immediately.
    Ok(codec::encode(&format!("order {order_id} placed"))?)
});
```

`ctx.detached` returns the child promise ID (`String`) so you can monitor it independently using `client.workflows().get(&id)` or `client.promises().get(&id)`.

The parent promise is settled as soon as the function returns. The child may still be pending or running.

## Idempotency and deterministic child IDs

The `ChildIdSequencer` increments a per-execution counter on every `ctx.step` / `ctx.sleep` / `ctx.rpc` / `ctx.detached` call. `ctx.version` and in-flight markers never consume a sequence number:

```
parent-id/0   ← first ctx.step call
parent-id/1   ← second ctx.step call
parent-id/2   ← ctx.sleep call
parent-id/3   ← ctx.detached call
```

The counter increments in the order the awaits occur in the async execution, not in source-code lexical order. For sequential calls this is the same thing. For branches, ensure the call order is consistent across retries (do not branch on non-deterministic inputs inside the workflow body). A call that lands on an existing child with a different identity is reported as a divergence instead of being silently reused.

`promise.create` is idempotent on the server: if the child promise already exists, the server returns the existing record. This means re-running the same workflow function is always safe as long as child IDs and call identities are the same.

## Divergence and changing code

Every child records which call created it, using tags it already carries:

| Call | Identity |
|---|---|
| `step`, `rpc`, `detached` | The function name: `workflow:fn` when the child carries it, otherwise `workflow:target` |
| `sleep` | `workflow:timer` equals `true` |

When a call claims `<parent>/<seq>` and a child with that ID already exists, the SDK compares the identity of the call with the identity stored on the child before using the child in any way. A stored child with neither tag has no identity and is not checked. This applies to children from the loaded journal and to children returned by an idempotent `promise.create`.

A mismatch means the code no longer makes the calls the run made before, for example a `step` and a `sleep` swapped places or a function was renamed. It is returned as `ClientError::Nondeterminism { child_id, expected, found }`, where `expected` is the `ChildIdentity` stored on the child and `found` is the identity of the current call:

```rust
match ctx.step("charge", vec![]).await {
    Err(ClientError::Nondeterminism { child_id, expected, found }) => { /* ... */ }
    other => { /* ... */ }
}
```

### Arguments

`step`, `rpc`, and `detached` also record the digest of their encoded arguments on the child as the tag `workflow:args` (lowercase hex SHA-256, see `ArgsDigest`). On replay, when the stored child carries the tag and the digest of the current call differs, the call fails with `ClientError::Nondeterminism` whose `expected` and `found` are `ChildIdentity::Arguments`. The identity check runs first. A stored child without the tag, such as one written before this check existed, is not checked. `sleep`, `now`, `random`, `uuid`, version markers, and in-flight markers carry no arguments and no tag.

### Unconsumed journal

A function can also diverge by stopping early. When a live attempt returns, with a value or an error, the SDK compares the last sequence position the code claimed with the journal length. If stored children remain past it, the result is replaced by `ClientError::Nondeterminism` with `expected` set to the identity of the first unconsumed child and `found` set to `ChildIdentity::Returned`. Suspension, divergence, and transient errors pass through unchanged, and so does any call that failed with a server error, network error, or timeout (the failure is reported as itself and the task is released for retry without consuming the retry policy; if the function caught the failure and returned anyway, the result is discarded and the task is still released), and version and in-flight markers are not part of the journal length, so they never trigger the check. The check also applies to inline children run by `step`.

A divergence is not a failure of the function, so the worker does not settle the promise:

- It is not retried against the retry policy and does not consume attempts.
- The worker releases the task, so a corrected deploy can resume the run where it stopped.
- The worker logs it at error level with the task ID, child ID, expected and found identities.
- An inline child that diverges propagates the error to its parent unchanged, so the parent is released, not rejected.

The SDK never rejects or resolves a stored child because of a divergence. Use the [replay debugger](debugging.md) to find the diverging call before deploying.

### Versioning code changes

`ctx.version(change_id, latest)` returns which version of a code change a run should follow. `latest` is a positive integer, and `0` means the code as it was before the change existed.

```rust
let v = ctx.version("add-fraud-check", 1).await?;
if v >= 1 {
    ctx.step("fraud-check", vec![]).await?;
}
ctx.step("charge", vec![]).await?;
```

The decision is made once per run and stored:

1. If the marker `<parent>/version/<change_id>` exists and is resolved, its stored value is returned.
2. Otherwise, if the current sequence position is less than the journal length, the run already went past this point under old code and the version is `0`.
3. Otherwise the run reaches this point for the first time and the version is `latest`.
4. In the last two cases the decision is persisted by creating the marker (tag `workflow:version` equal to `change_id`) and resolving it with the version, so later attempts read the same answer.

Failing to read or write the marker is a transient error, not a function failure: the call returns `ClientError::Transient` and the worker releases the task without consuming a retry. A failed journal load is handled the same way.

The marker lives outside the sequence, so adding `ctx.version` to existing code does not shift the IDs of existing children. Once no run that can return `0` is still in flight, delete the `0` branch and then the `ctx.version` call itself.

## Interrupted effects

Functions are idempotent by default: an interrupted attempt is simply run again. Register a function as not idempotent when running it twice is unsafe:

```rust
use durable_nats_sdk::worker::RegistrationOptions;

client.register_with_options(
    "charge-card",
    |ctx, args| async move { charge(ctx, args).await },
    RegistrationOptions::new().not_idempotent(),
);
```

An attempt of such a function that started but left no recorded outcome is reported to the caller as `ClientError::Interrupted { child_id }` instead of being run again, so workflow code can tell "the effect failed" (`ClientError::Rejected`) apart from "the effect may or may not have happened". An interrupted rejection carries the value header `workflow:error` equal to `interrupted`.

How the interruption is detected depends on how the function runs:

- **Inline child** (locally registered, run by `ctx.step` inside the parent): the child promise is the marker. If the child was already in the loaded journal and still pending when the parent reaches it, a previous attempt opened it and never settled it. The SDK rejects the child as interrupted and returns the error without running the function.
- **Task** (the function is delivered to a worker on its own task): before running it, the worker probes `<promise>/inflight/0`, `/1`, ... until a 404. If the last marker is still pending, a previous attempt crashed mid-run: the worker resolves that marker, fulfills the task as rejected with the interrupted value, and does not run the function. Otherwise it creates the next marker as pending (tag `workflow:marker` equal to `inflight`), runs the function, and resolves the marker once the attempt ends in any way the worker observes.

Only a 404 ends the marker probe. Any other failure to probe, create, or resolve a marker releases the task without running the function or consuming a retry. Markers are created with the never-expires timeout so they stay pending until resolved.

Decide in workflow code what an interrupted effect means, for example by looking the charge up in the payment provider before trying again:

```rust
match ctx.step("charge-card", args).await {
    Err(ClientError::Interrupted { .. }) => ctx.step("lookup-charge", vec![]).await,
    other => other,
}
```

### Provider operation keys

An external effect needs an identity that the provider can recognize when a
worker disappears after the provider accepted the request but before the SDK
settled the child. Use `ctx.provider_key()` inside the child that performs the
effect:

```rust
client.register("charge-card", |ctx, args| async move {
    let amount: u64 = codec::decode(&args[0])?.unwrap_or_default();
    let key = ctx.provider_key();
    let receipt = provider.charge(key.as_str(), amount).await?;
    Ok(codec::encode(&receipt)?)
});
```

The key is derived from the configured origin, the root workflow run, and the
executing child ID. Two calls in the same run get different child IDs, two runs
get different keys, and two origins get different keys. Retries and replacement
workers derive the same key for the same child. The token is bounded ASCII and
safe to pass as a provider idempotency key. The existing child ID layout and
stored IDs are unchanged.

Children written by this SDK carry the root run in `workflow:run`. When
replaying older work, the worker follows recorded parent links until it finds
the root. Independent runs keep their own identity even when their IDs share
a prefix. A TypeScript client records the root's own ID in its branch tag.
The worker recognizes that form and follows explicit parent links on children.

If the ancestry cannot be established because a parent is missing, the chain
cycles, or it exceeds the bound, the worker does not execute the child. It
releases the task and reports an indeterminate root run identity, leaving the
task pending so it can run after the retained ancestry is repaired. Provider
code must not run with a guessed key.

Detached children belong to the run that created them, not to a new run. A
workflow started independently is its own root even when its ID resembles a
child path.

When the provider honors idempotency keys, the child can stay idempotent: a
replacement may execute it again, and the provider returns the receipt it
already created instead of charging again. Registering the child as
`not_idempotent` still makes the SDK refuse an unsafe repeat when the provider
cannot deduplicate.

A provider that does not honor idempotency keys can still be reconciled if it
supports receipt lookup by a client reference. Register the charge as
non-idempotent, catch `ClientError::Interrupted`, and derive the same key from
the interrupted child before deciding what to do next:

```rust
match ctx.step("charge-card", args).await {
    Err(ClientError::Interrupted { child_id }) => {
        let key = ctx.provider_key_for_step(child_id.clone());
        let lookup = codec::encode(&key.as_str())?;
        match ctx.step("lookup-charge", vec![lookup]).await {
            // The provider accepted the charge. Settle local state from the
            // receipt instead of charging again.
            Ok(receipt) => Ok(receipt),
            Err(ClientError::NotFound { .. }) => {
                // No provider effect was recorded. A new logical child is a
                // new charge attempt with its own provider key.
                ctx.step("charge-card-retry", args).await
            }
            Err(error) => Err(error),
        }
    }
    other => other,
}
```

The SDK cannot know whether the provider accepted a request. It only knows
that the child started and has no settled outcome. The provider receipt is the
authority for the external effect; the durable child remains the authority for
the local outcome. A missing receipt means the provider has no record under
that key, not proof that a network request never reached it. Apply the
provider's own receipt and reconciliation guarantees when deciding whether to
retry.

The runnable `provider_ledger` example shows both keyed retry and
receipt-only reconciliation. The integration tests exercise the actual
provider-accepted/engine-unsettled boundary with `LocalNetwork` and a
replacement worker.

## Undoing completed steps

When a later step fails, undo completed work with a compensating step. A
rejected child comes back as `Err(ClientError::Rejected(..))` at the `await`,
so a `match` on the charge step can continue with the cleanup:

```rust
async fn booking_workflow(ctx: Context, args: Vec<Value>) -> Result<Value> {
    let request: BookingRequest = codec::decode(&args[0])?
        .ok_or_else(|| ClientError::Terminal("missing booking request".to_owned()))?;
    let reserve_key = format!("{}/reserve", ctx.corr_id());
    let charge_key = format!("{}/charge", ctx.corr_id());
    let release_key = format!("{}/release", ctx.corr_id());

    let reserve = ReserveRequest {
        key: reserve_key,
        seat: request.seat,
    };
    let seat: String = codec::decode(
        &ctx.step("reserve-seat", vec![codec::encode(&reserve)?])
            .await?,
    )?
    .ok_or_else(|| ClientError::Terminal("reserve returned no seat".to_owned()))?;

    let charge = ChargeRequest {
        key: charge_key.clone(),
        seat: seat.clone(),
        card: request.card,
    };
    match ctx.step("charge-card", vec![codec::encode(&charge)?]).await {
        Ok(value) => {
            let receipt: String = codec::decode(&value)?
                .ok_or_else(|| ClientError::Terminal("charge returned no receipt".to_owned()))?;
            Ok(codec::encode(&json!({
                "status": "booked",
                "seat": seat,
                "receipt": receipt,
            }))?)
        }
        Err(ClientError::Interrupted { .. }) => {
            let reconcile = ReconcileRequest {
                key: charge_key.clone(),
            };
            let lookup: Option<ChargeLookup> = codec::decode(
                &ctx.step("reconcile-charge", vec![codec::encode(&reconcile)?])
                    .await?,
            )?;
            match lookup {
                Some(ChargeLookup::Committed) => {
                    return codec::encode(&json!({
                        "status": "booked",
                        "seat": seat,
                        "reconciled": true,
                    }));
                }
                Some(ChargeLookup::Unknown) | None => {
                    return codec::encode(&json!({
                        "status": "payment_unknown",
                        "seat": seat,
                        "chargeKey": charge_key,
                    }));
                }
                Some(ChargeLookup::ConfirmedAbsent) => {}
            }
            let release = ReleaseRequest {
                key: release_key.clone(),
                seat: seat.clone(),
            };
            ctx.step("release-seat", vec![codec::encode(&release)?])
                .await?;
            Ok(codec::encode(&json!({
                "status": "cancelled",
                "seat": seat,
                "seatReleased": true,
            }))?)
        }
        Err(ClientError::Rejected(_)) => {
            let release = ReleaseRequest {
                key: release_key.clone(),
                seat: seat.clone(),
            };
            ctx.step("release-seat", vec![codec::encode(&release)?])
                .await?;
            Ok(codec::encode(&json!({
                "status": "cancelled",
                "seat": seat,
                "seatReleased": true,
            }))?)
        }
        Err(error) => Err(error),
    }
}
```

The executable workflow and fake provider are in
[`tests/booking_compensation_test.rs`](../tests/booking_compensation_test.rs).

Required cleanup is a recorded step in the `Err` branch. A `ctx.detached`
child is not a cleanup mechanism: the run neither waits for it nor observes its
failure, so the run can finish as cancelled while the seat is still reserved.
On a local network the child stays pending after the run finishes. Use a
detached child only for work whose outcome the run does not depend on.

Each external effect takes an idempotency key derived from the run and step
identity, such as `<run>/charge`. A replacement worker may reach the provider
again after a crash, and the provider uses that key to deduplicate the effect.
Register the charge as `not_idempotent` so an interrupted attempt returns
`ClientError::Interrupted` instead of charging again.

`ClientError::Interrupted` means the effect may have happened. Reconcile with
the provider by idempotency key, and release only when the provider reports
that the charge did not happen. Treating an interrupted charge as a plain
decline can release a seat that was paid for. Here the charge handler reserves
`Rejected` for an explicit decline. The lookup returns `Committed`,
`ConfirmedAbsent` or `Unknown`. A missing record gives `payment_unknown`
and keeps the seat reserved. Record the charge key for later review and use
a new lookup step to obtain fresh evidence. See the
[payment recovery guide](../../../../docs/external-effect-recovery.md).

`Drop` is not a durable cleanup surface. When a run suspends, the handler
future is dropped, so a `Drop` guard runs synchronously at that point and
again whenever a replay drops or finishes the future. It cannot await a
recorded step: a `ctx.step` future created in `Drop` is never polled, and the
test observes no cleanup child and no SDK log about the guard. Put required
cleanup in the `Err` branch, where it runs only for the failure it undoes and
is recorded in the journal.

The SDK does not provide:

- a compensation-specific terminal result: the workflow returns whatever value
  the application chooses, and the engine does not mark a run as compensated
  or cancelled;
- a structured hand-off to a person: reconciliation is an ordinary step, with
  no built-in escalation queue;
- cancellation-driven compensation: the engine's cancel settles the run, and
  an optional worker cleanup hook reports evidence; the hook does not choose
  or execute durable compensation steps.

## Failure modes and replay

### Worker crash mid-execution

1. The worker process dies. Its task lease expires after `ttl` milliseconds.
2. The server transitions the task back to `pending` and publishes an execute message to any available worker in the group.
3. The new worker calls `DurableEngine::load_cache`: it probes `<parent>/0`, `<parent>/1`, ... and loads the child promises, settled and pending, into the `EffectsCache`.
4. The function body runs from the top. Settled steps return cached values; the first un-settled step executes normally.

No child step that has already settled will be re-executed. This is the core safety guarantee.

### Function returns `Err`

When the function returns `Err(_)`, the retry policy decides whether to retry (via `task.release`) or reject the root promise (via `task.fulfill(rejected)`). On retry, the application failure count increments. The `EffectsCache` is rebuilt from the server on every retry attempt, so already-settled children are still replayed from cache. The count is telemetry only. It survives replacement with `task.retry_accounting.v1` and resets in a replacement worker without it; see [Retry, recovery, and replacement](retries.md).

### What side effects to avoid in workflow bodies

The workflow function body may be re-executed many times (once per retry, once per crash-resume). Safe operations inside the body:
- Logging and tracing.
- Reading from `ctx.get_dependency`.
- Reading the clock, randomness, or a UUID through `ctx.now()`, `ctx.random()`, and `ctx.uuid()`.
- Calling `ctx.step` / `ctx.sleep` / `ctx.rpc` / `ctx.detached`.
- Deserializing values already obtained from `ctx.step`.

Unsafe (non-idempotent) operations to move into child functions:
- Charging payment instruments.
- Sending emails or push notifications.
- Writing to external databases (unless the external system is idempotent with the same key).
- Any I/O that must happen exactly once.

Child functions are also potentially re-executed on retry (if they themselves fail), but their promise ID is stable - once a child settles, its result is cached forever and will not be re-executed in the parent's replay path.

## Racing branches and timed waits

`ctx.race(Race)` starts child calls, external waits, and timers together and
returns the first branch the engine settled. "First" means the first
settlement committed in the origin, not the first one a worker happened to
observe. The engine assigns each promise a settlement sequence in the
settling write, and a rejection counts as a settlement. The race records the
winning branch index and promise ID in a choice child, so replay returns the
same answer when it reads branches in code order or receives executions in a
different order. Tests:
`race_uses_settlement_sequence_and_records_a_replayable_choice`,
`race_with_two_branches_settled_before_the_first_suspend_uses_sequence`,
`live_race_uses_settlement_sequence_and_replays`.

A race claims one sequence position for the choice child, then one fixed
position for every child-producing branch before it waits. Replay reads the
choice first and still claims every branch position, so the unconsumed-journal
check does not fire. External wait IDs do not consume positions; they are
recorded in the choice. Test:
`race_uses_settlement_sequence_and_records_a_replayable_choice`.

Every child branch and every external branch in a `Race` needs a finite
timeout, set with `Race::timeout` or `Race::timeout_at`. A child without one is
rejected before any child is created. Test:
`race_rejects_a_child_branch_without_a_finite_timeout`.

Racing requires the engine capability `promise.settlement_sequence.v1`.
Without it, `ctx.race` and `ctx.timed_wait` return
`ClientError::EngineIncompatible` before claiming a sequence or creating any
promise. There is no fallback to worker observation order. Test:
`race_requires_the_settlement_sequence_capability_before_creating_anything`.

An error can win. The race returns the first-settled branch's typed outcome in
`RaceOutcome::value`, including a rejection, and replay returns the same
outcome. Test:
`race_with_an_erroring_first_branch_returns_the_typed_rejection`.

When two timers are due in one engine dispatch, the engine settles them in
`(timeoutAt, id)` order before assigning settlement sequences. The race uses
that recorded order, including when the deadlines are equal. Tests:
`race_two_timers_due_in_one_dispatch_use_timeout_then_id_order`,
`race_two_timers_with_the_same_deadline_use_id_order`.

A worker can crash after observing a branch and before writing the choice.
The replacement worker derives the same winner from the settlement sequence
and writes the choice once. Test:
`race_crash_before_the_choice_write_replays_the_same_winner`.

### Timed waits

`ctx.timed_wait(id, timeout)` and `ctx.timed_wait_until(id, deadline)` are a
race between an external wait and a workflow-owned timer child. Approval must
settle strictly before the deadline: at exactly the deadline the timeout wins.
Tests: `timed_wait_approval_before_the_deadline_wins_and_cleans_the_timer`,
`timed_wait_times_out_when_approval_arrives_exactly_at_the_deadline`,
`timed_wait_approval_after_the_deadline_loses`.

After the choice is recorded, the SDK settles its own losing timer so the
broker registration is purged. It never settles the external wait from the
workflow side. Tests:
`timed_wait_approval_before_the_deadline_wins_and_cleans_the_timer`,
`timed_wait_timeout_leaves_the_external_wait_pending`,
`live_timed_wait_purges_the_losing_timer_registration`.

Losers keep running and are ignored. The SDK does not cancel a losing child,
settle a losing external wait, or wait for a loser before returning. A loser
that finishes after the parent leaves the root value and state unchanged and
does not wake the parent. Tests:
`race_leaves_the_loser_running_after_the_parent_finishes`,
`live_race_loser_finishes_after_the_parent_without_changing_the_root`.

A root deadline is an ordinary settlement. If it fires while a race is in
progress, the root stays timed out and late child results do not change it.
Test: `race_root_deadline_during_a_race_leaves_the_root_timed_out`.

```rust
use durable_nats_sdk::context::Race;
use std::time::Duration;

client.register("approval-or-deadline", |ctx, args| async move {
    let outcome = ctx
        .race(
            Race::new()
                .external("approval")
                .timeout(Duration::from_secs(30))
                .timer(Duration::from_secs(30)),
        )
        .await?;

    match outcome.branch {
        0 => Ok(outcome.value?),
        _ => Ok(codec::encode(&"deadline")?),
    }
});
```

## Parallel fan-out

The SDK does not provide a `beginStep`-style parallel fan-out primitive. `ctx.step` is always sequential: each call either returns immediately (cache hit) or suspends the parent. Launching multiple concurrent `ctx.step` calls with `tokio::join!` is not safe because each suspension only registers one callback with the server.

If you need parallel fan-out, dispatch multiple `ctx.detached` calls and then poll the resulting child promise IDs using `client.workflows().get` in a loop, or implement a bespoke aggregator pattern.

## Complete example: chained step, sleep, retry

This pattern combines `ctx.step`, `ctx.sleep`, and `ctx.retry_attempt()` to demonstrate a workflow that fails on early attempts and succeeds on the third, with caching of the expensive first step across retries. The counter branch is only a failure injector for the example: do not use an attempt counter for control flow in a real workflow, because a replacement worker starts at `0`. See [safe telemetry and branching](retries.md#safe-telemetry-and-branching).

```rust
use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::codec;
use durable_nats_sdk::retry::RetryPolicy;
use std::time::Duration;

let mut client = Client::connect(ClientConfig::new("nats://127.0.0.1:4222").group("demo")).await?;

client.register("fetch-data", |_ctx, args| async move {
    let id: String = codec::decode(&args[0])?.unwrap_or_default();
    // Expensive, idempotent operation.
    Ok(codec::encode(&format!("data-for-{id}"))?)
});

let policy = RetryPolicy {
    max_attempts: 3,
    base_delay_ms: 100,
    max_delay_ms: 2_000,
    multiplier: 2.0,
    policy_id: None,
};

client.register_with_policy("workflow", |ctx, args| async move {
    let id: String = codec::decode(&args[0])?.unwrap_or_default();

    // On retry, this is replayed from cache - not re-fetched.
    let data_val = ctx.step("fetch-data", vec![args[0].clone()]).await?;

    // Also replayed from cache on retry.
    ctx.sleep(Duration::from_millis(500)).await?;

    // Demonstration only: fail on the first two executions in this worker.
    if ctx.retry_attempt() < 2 {
        return Err(anyhow::anyhow!(
            "transient failure on attempt {}",
            ctx.retry_attempt()
        )
        .into());
    }

    let data: String = codec::decode(&data_val)?.unwrap_or_default();
    Ok(codec::encode(&format!("processed: {data} for {id}"))?)
}, policy);
```
