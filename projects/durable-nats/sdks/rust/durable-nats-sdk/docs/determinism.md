# Deterministic workflows

A workflow body runs from the top again after a retry, a crash, or a worker
replacement. Calls on `ctx` claim sequence numbers, and the promise at
`<parent>/<seq>` is the journal entry for that call. Replay matches the same
call at the same position to the stored promise.

A value read directly from the process can change between those runs. Record
it through `ctx` instead.

## Safe recorded values

Use `ctx.now()`, `ctx.random()`, and `ctx.uuid()` for values that must stay
fixed for the life of a run:

| Helper | Recorded value | Journal identity |
|--------|----------------|------------------|
| `ctx.now().await?` | Milliseconds since the Unix epoch | `durable-nats:now` |
| `ctx.random().await?` | Float in `[0, 1)` | `durable-nats:random` |
| `ctx.uuid().await?` | Canonical lowercase RFC 4122 version 4 UUID | `durable-nats:uuid` |

Each helper claims the next sequence number and stores an ordinary child
promise at `<parent>/<seq>`. The first execution creates and resolves it
inline. Replay finds the same child and returns its stored value without
calling the generator again.

```rust
use durable_nats_macros::function;
use durable_nats_sdk::context::Context;
use durable_nats_sdk::error::Result;
use durable_nats_sdk::recorded::{EpochMillis, UnitInterval, Uuid};

#[function]
async fn record_values(ctx: Context) -> Result<(EpochMillis, UnitInterval, Uuid, Uuid)> {
    let started = ctx.now().await?;
    let jitter = ctx.random().await?;
    let first_id = ctx.uuid().await?;
    let second_id = ctx.uuid().await?;
    Ok((started, jitter, first_id, second_id))
}
```

The two UUID calls claim different positions, so they have different journal
identities and different values. A replay of the same run returns both stored
values. A different run has a different journal and records its own values.

Swapping a recorded value for another call at the same position is reported as
`ClientError::Nondeterminism`, just like swapping any other child call.

## Unsafe ambient reads

Calling a UUID generator directly in the workflow body is unsafe because it
produces a fresh value on every attempt. The example uses the SDK's public
generator directly to show the hazard. A generator from any other source has
the same replay problem.

```rust
use durable_nats_macros::function;
use durable_nats_sdk::codec;
use durable_nats_sdk::context::Context;
use durable_nats_sdk::error::Result;
use durable_nats_sdk::recorded::Uuid;

#[function]
async fn remember(_ctx: Context, request_id: Uuid) -> Result<String> {
    Ok(request_id.to_string())
}

#[function(allow_nondeterminism)]
async fn ambient_uuid(ctx: Context) -> Result<String> {
    let request_id = Uuid::sample();
    let result = ctx
        .step("remember", vec![codec::encode(&request_id)?])
        .await?;
    Ok(codec::decode::<String>(&result)?.unwrap_or_default())
}
```

The step argument is part of the child's journal identity through its argument
digest. On the first run, `<parent>/0` records the digest of the first UUID.
On replay, `Uuid::sample()` returns a different UUID, so the current digest
does not match. The replay error has this shape, with different digests:

```text
nondeterminism at order-42/0: stored child is arguments 9d1c..., current call is arguments 73af...
```

The replay debugger reports the same condition as
`ReplayOutcome::Diverged` with `ChildIdentity::Arguments` on both sides. Use
`ctx.uuid().await?` to make the step argument stable.

The `#[function]` lint catches common direct clock, random, and UUID
constructors in an annotated body, including `Uuid::sample()`,
`UnitInterval::sample()`, and `EpochMillis::now()`. Its UUID findings should
be read as a request to use `ctx.uuid()`. It also warns on direct
`ctx.retry_attempt()` and `ctx.attempt()` reads, because the worker-local
application retry counter changes across retries and replacements. The lint
does not follow calls into helper functions, and it does not inspect closures
passed directly to `register`. Those paths are diagnosed at replay when the
value changes a recorded call. The example above intentionally uses
`Uuid::sample()` and opts out of the lint so the hazard stays runnable.

An ambient value that only changes local control flow, without changing any
recorded call or leaving a stored child unconsumed, is never diagnosed. There
is no journal entry to compare. Keep ambient reads out of workflow bodies
even for local-only decisions.

### Attempt counters

`ctx.retry_attempt()` and its alias `ctx.attempt()` read the worker-local
application failure count when the capability is absent. They are telemetry,
not recorded values: the count changes between executions and may be
engine-retained when `task.retry_accounting.v1` is available. The `#[function]`
lint warns on direct reads. Use
`#[function(allow_nondeterminism)]` only when the read is intentional
telemetry, and never let the value choose steps, arguments, or return values.
See [Retry, recovery, and replacement](retries.md#safe-telemetry-and-branching).

## Steps and child workflows

Use a step as a leaf effect when the child performs one operation and needs
no durable calls of its own. Use an orchestrating child when that part of the
workflow has its own sequence of recorded calls. Call the child with
`ctx.step`, and keep the child's calls in a stable order.

```rust
use durable_nats_macros::function;
use durable_nats_sdk::codec;
use durable_nats_sdk::context::Context;
use durable_nats_sdk::error::Result;
use durable_nats_sdk::recorded::Uuid;

#[function]
async fn leaf_effect(_ctx: Context, prefix: String, request_id: Uuid) -> Result<String> {
    Ok(format!("leaf:{prefix}:{request_id}"))
}

#[function]
async fn child_workflow(ctx: Context, prefix: String) -> Result<String> {
    let request_id = ctx.uuid().await?;
    let result = ctx
        .step(
            "leaf_effect",
            vec![codec::encode(&prefix)?, codec::encode(&request_id)?],
        )
        .await?;
    Ok(codec::decode::<String>(&result)?.unwrap_or_default())
}

#[function]
async fn parent_workflow(ctx: Context) -> Result<String> {
    let result = ctx
        .step(
            "child_workflow",
            vec![codec::encode(&"child".to_owned())?],
        )
        .await?;
    Ok(codec::decode::<String>(&result)?.unwrap_or_default())
}
```

For a parent run named `root`, this journal layout is stable across replay:

| Promise | Call |
|---------|------|
| `root/0` | `child_workflow` step |
| `root/0/0` | Recorded UUID inside the child |
| `root/0/1` | `leaf_effect` step |

If the child is registered in the same worker, it runs inline. Otherwise the
parent suspends until a worker settles the child. The child keeps its own
journal below its promise ID, so its recorded values and leaf effects replay
in order.

## Racing executions

The engine keeps one value for a journal position. Creating a promise that
already exists returns the original record, and settling a promise that is
already settled returns the first settlement. When two executions race, both
may generate a local value, but the SDK returns the value decoded from the
record the engine retained. The losing execution therefore returns the same
value as the winner and as every later replay.

See [workflow patterns](workflows.md#recorded-time-randomness-and-uuids) and
[the API reference](api.md#context) for the call identities and value types.
