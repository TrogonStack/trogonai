# Client Reference

## Setting up a Client instance

### `Client::connect(config)`: networked (NATS + HTTP)

```rust
use durable_nats_sdk::client::{Client, ClientConfig};

let config = ClientConfig::new(
    "nats://127.0.0.1:4222",  // NATS URL: work delivery
    "http://127.0.0.1:8080",  // Connect-RPC HTTP URL: all SDK requests
)
.group("my-workers")  // worker group (default: "default")
.pid("worker-1")      // process ID for heartbeats (default: random hex)
.ttl(30_000)          // task lease TTL in ms (default: 30 000)
.http_body_limit(4_194_304); // encoded HTTP body ceiling (default: 4 MiB)

let client = Client::connect(config).await?;
```

The server must be started with `durable-nats connect-serve`. Requests go over HTTP; work delivery (execute/unblock) stays on NATS.
`http_body_limit` is checked against the encoded Connect JSON body before a
request is sent. A larger body returns `ClientError::PayloadTooLarge` without
a POST. See [Payload limits](payload-limits.md).

### Engine discovery

Use `client.engine_info().await?` to read the capability contract of the
engine instance that answers. The response contains the protocol version,
engine version, process instance ID, capability names, and scope.

```rust
use durable_nats_sdk::engine::{ENGINE_INFO_CAPABILITY, ENGINE_INFO_SCOPE};

let info = client.engine_info().await?;
assert_eq!(info.scope, ENGINE_INFO_SCOPE);
if info.supports(ENGINE_INFO_CAPABILITY) {
    println!("responding engine supports discovery");
}
```

The scope is `responding_instance`. It says nothing about other engine
processes in a deployment. A rolling upgrade can route the request to a
different instance than the one that later serves worker traffic, so fleet-wide
requirements need separate verification.

The supported Rust client contract is:

| Constant | Value |
|----------|-------|
| `RUST_CLIENT_REQUIRED_CAPABILITIES` | empty |
| `RUST_CLIENT_OPTIONAL_CAPABILITIES` | `engine.info.v1` |

Discovery is optional for normal client operation. `Client::connect` and
`Client::local` do not probe it.

Discovery errors are typed:

- `ClientError::EngineIncompatible` means the engine has no `engine.info`
  operation or returned an invalid discovery response. `status` preserves a
  legacy response status when one exists.
- `ClientError::EngineUnavailable` means a transient status or transport
  failure prevented discovery. `engine_discovery_cause()` returns the original
  failure when available.
- Authentication and authorization failures remain
  `ClientError::ServerError` with their original status, such as 401 or 403.

Legacy NATS engines can answer with 400, 404, or 501. Legacy Connect engines
can answer with HTTP 404. These map to `EngineIncompatible`. A timeout, 408,
429, 5xx, or connection failure maps to `EngineUnavailable` and can be retried.

### `Client::local()`: in-process, no NATS

```rust
use durable_nats_sdk::client::Client;

let client = Client::local();
```

`LocalNetwork` implements the full server state machine in-process. It is suitable for unit tests; use it wherever you would otherwise need Docker. The worker loop (`start()`) is not available with this backend because the subscribe path uses `async_nats::Client::subscribe` directly.

## Workflow client (primary API)

`client.workflows()` returns a `WorkflowClient`. This is the recommended entry point for starting and querying workflow instances.

### Start

```rust
let handle = client
    .workflows()
    .start(
        "order-ORD-999",        // unique workflow instance ID
        "process-order",         // registered function name
        &serde_json::json!({"order_id": "ORD-999"}),
    )
    .await?;
```

`workflows().start(id, fn_name, args)` creates a promise tagged with `workflow:target` and `workflow:fn`, then returns a `Handle` for awaiting the result. The call is idempotent: if a workflow with the same `id` already exists the server returns the existing record without error.

### Start a deployment version

Use `start_with_options` with `StartOptions::version` to record the function
deployment version on the run:

```rust
use durable_nats_sdk::client::StartOptions;

let handle = client
    .workflows()
    .start_with_options(
        "order-ORD-999",
        "process-order",
        &serde_json::json!({"order_id": "ORD-999"}),
        StartOptions::new().version("v2"),
    )
    .await?;
```

The version is explicit at the call site. A start without `version` writes no
`workflow:fn-version` tag and is a legacy run. The tests
`start_paths_write_the_version_tag_only_when_requested` and
`connect_start_body_preserves_the_version_tag` pin the NATS and Connect
request paths.

Child starts use the same explicit option through `ChildOptions`. For
example:

```rust
use durable_nats_sdk::context::ChildOptions;

let child = ctx
    .step_with_options(
        "charge-card",
        vec![],
        ChildOptions::new().version("v2"),
    )
    .await?;
```

`step_with_version`, `rpc_with_options`, `rpc_with_version`,
`detached_with_options`, `detached_with_version`, `run_with_options`, and
versioned race branches expose the same choice on the other child-start
paths. The tests `child_start_paths_write_the_version_and_use_the_exact_registration`
and `detached_child_version_is_explicit_and_unversioned_child_has_no_tag` pin
the tag and exact local registration behavior.

### Parked versioned work

A versioned run whose dispatch has not been acquired stays pending and keeps
its lease version. `task.get` exposes a `parked` record with reason
`version_unavailable`, the required function, version, and subject. This is a
routing observation, not proof that no compatible capacity exists. The live
test `versioned_child_parks_until_v2_announce_wakes_it` pins the record and
the unchanged lease version.

A matching `worker.announce` re-offers the parked task immediately. Without
an announce, the engine uses its fixed 30 second backstop. The live test
`versioned_child_parks_until_v2_announce_wakes_it` proves the announce wake
completes before that backstop.

### Get

```rust
let promise = client.workflows().get("order-ORD-999").await?;
println!("state: {}", promise.state); // pending | resolved | rejected | rejected_timedout
```

Returns `ClientError::ServerError { code: 404, .. }` when not found.

## Advanced: promise client (low-level escape hatch)

`client.promises()` returns a `PromiseClient` for direct promise manipulation. This is a low-level interface not needed for typical workflow usage.

### Create

```rust
use durable_nats_sdk::promises::CreateOptions;
use durable_nats_sdk::codec;

let param = codec::encode(&"hello")?;
let (promise, handle) = client
    .promises()
    .create(
        CreateOptions::new("my-task-1", i64::MAX)
            .param(param)
            .tag("workflow:target", "nats://workers.my-workers")
            .tag("workflow:fn", "process"),
    )
    .await?;
```

`CreateOptions::new(id, timeout_at)` is the required base. `timeout_at` is a Unix millisecond timestamp; `i64::MAX` means never expire. Optional builder methods:

| Method | Description |
|--------|-------------|
| `.param(value: Value)` | Encode the input payload. |
| `.tag(key, value)` | Add a single string tag. |
| `.tags(HashMap<String, String>)` | Add multiple tags at once. |

**Return value**: `(DurablePromise, Handle)`. `DurablePromise` is the server record; `Handle` is used to await the result.

### Get

```rust
let promise = client.promises().get("my-task-1").await?;
println!("state: {}", promise.state); // pending | resolved | rejected | rejected_timedout
```

Returns `ClientError::ServerError { code: 404, .. }` when not found.

### Resolve

```rust
use durable_nats_sdk::codec;

let value = codec::encode(&42i64)?;
let settled = client.promises().resolve("my-task-1", value).await?;
assert!(settled.is_resolved());
```

### Reject

```rust
let err_value = codec::encode(&"something went wrong")?;
let settled = client.promises().reject("my-task-1", err_value).await?;
assert!(settled.is_rejected());
```

Both `resolve` and `reject` accept `Value::default()` when you do not need to carry a payload.

## Awaiting results

`Handle` is returned by `workflows().start()` and `promises().create()`.

### `Handle::await_result`

```rust
let result: durable_nats_sdk::wire::Value = handle.await_result().await?;
```

Polling runs while the SDK sets up its best-effort push listener. Poll intervals start at 100 ms and double up to 5 seconds. The five-minute wait budget covers listener setup, registration, and in-flight reads. When the budget expires, the SDK drops its local wait and returns `ClientError::AwaitTimeout`. A listener registration that already committed can remain until the promise settles.

Transport failures during the wait do not end it early. The poll continues
with jittered backoff until the deadline, while the listener path remains a
best-effort shortcut. The listener address is stable for one transport and
promise, so repeated waits do not accumulate registrations. See
[Outage traffic and caller waits](outages.md).

`ClientError::PromiseTimedOut { id }` reports that the workflow reached its own deadline. `ClientError::Interrupted { child_id }` identifies an effect with an unknown outcome. For a top-level handle, `child_id` is the promise ID. Ordinary and canceled rejections continue to return `ClientError::Rejected(msg)`.

## Schedule client

`client.schedules()` returns a `ScheduleClient`.

### Create

```rust
use durable_nats_sdk::schedules::ScheduleCreateOptions;

let sched = client
    .schedules()
    .create(
        ScheduleCreateOptions::new(
            "hourly-report",       // schedule ID
            "0 * * * *",           // cron expression (minute-granularity, UTC)
            "report-{ts}",         // promise ID template: {ts} is replaced by the tick ms
            i64::MAX,              // promise timeout (ms Unix timestamp)
        )
        .promise_tag("workflow:target", "nats://workers.report-workers")
        .promise_tag("workflow:fn", "generate-report"),
    )
    .await?;

println!("next run at: {}", sched.next_run_at);
```

`ScheduleCreateOptions::new(id, cron, promise_id, promise_timeout)` is the required base. Optional:

| Method | Description |
|--------|-------------|
| `.promise_param(value: Value)` | Payload passed to each created promise. |
| `.promise_tag(key, value)` | Tag added to each created promise. |

**Tags on created promises**: to route the created promises to a worker, set `workflow:target` to `nats://workers.<group>` and `workflow:fn` to the function name.

### Get

```rust
let sched = client.schedules().get("hourly-report").await?;
println!("cron: {}", sched.cron);
println!("last run: {:?}", sched.last_run_at);
```

### Delete

```rust
client.schedules().delete("hourly-report").await?;
```

Returns `Ok(())` on success. The `LocalNetwork` backend also aborts the in-process cron task.

## Signal inbox

`client.signals()` returns a `SignalClient` for the durable logical signal
inbox. Send a named message with `SignalSendOptions`, read its receipt,
bind a workflow generation, consume with a replay-stable cursor, and close
the inbox:

```rust
use durable_nats_sdk::signals::{SignalReceiveOptions, SignalSendOptions};

let signals = client.signals();
let sent = signals
    .send(SignalSendOptions::new("order-42", "approval", "approval-7"))
    .await?;
assert_eq!(sent.receipt.sequence, 1);

let received = signals
    .receive(
        SignalReceiveOptions::new("order-42", "approval")
            .generation(1)
            .cursor(0),
    )
    .await?;
```

The in-process `Client::local()` backend does not implement signals. See
[Signal inbox](signals.md) for receipts, errors, rollover, and the
workflow `Context` API.

## Closing the connection

There is no explicit `close` or `disconnect` method. Drop the `Client` value to release the underlying `async_nats::Client`. When using the worker loop, abort the `tokio::task::JoinHandle` returned by `tokio::spawn(async move { client.start().await })`. See [Resource bounds for finished runs](resource-bounds.md) for the measured caller, worker, and close counts.

## Raw wire protocol

If you need to send raw NATS envelopes without the SDK abstraction, publish to:

```
workflow.requests.<url-safe-base64(group)>
```

with a `Workflow-Reply-To` header pointing to a NATS inbox you subscribe to. The body must be a JSON `RequestEnvelope`. See `src/network.rs` (`NatsNetwork::send`) and `src/wire.rs` for the exact types.

Origins longer than 1,024 UTF-8 bytes use a bounded digest token. Use
`network::publish_subject` instead of constructing that subject yourself; the
envelope still carries the full origin. Worker targets and subscriptions use
`network::worker_subject`. See [Origin and worker routing](../../../../docs/routing.md).
