# Getting Started

## Installation

`durable-nats-sdk` is not yet published to crates.io. Add it as a path dependency.

**Local path** in a checkout:

```toml
[dependencies]
durable-nats-sdk = { path = "../durable-nats-sdk" }
tokio = { version = "1", features = ["full"] }
serde_json = "1"
anyhow = "1"
```

If you want the `#[function]` proc-macro, add the companion crate:

```toml
[dependencies]
durable-nats-macros = { path = "../durable-nats-macros" }
```

## Running the server

The SDK connects to `durable-nats` via both NATS and Connect-RPC HTTP. Start the server with `connect-serve`:

```sh
# Build (run once from the durable-execution workspace root)
cargo build

# Start with a local NATS instance
nats-server --jetstream &
./target/debug/durable-nats connect-serve \
    --nats-url nats://127.0.0.1:4222 \
    --http-addr 127.0.0.1:8080 \
    --partitions 1
```

Work delivery (execute/unblock messages) travels over NATS. All SDK requests go over the Connect-RPC HTTP endpoint. Both are required.

## First example: client only

This example starts a workflow, resolves it externally, and awaits the result. It uses `Client::local()` so no server or NATS connection is required.

```rust
use durable_nats_sdk::client::Client;
use durable_nats_sdk::codec;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let client = Client::local();

    // Start a workflow instance with a 10-minute timeout.
    let handle = client
        .workflows()
        .start("order-42", "process-order", &serde_json::json!({"order_id": "ORD-42"}))
        .await?;

    println!("workflow started: order-42");

    // Resolve the promise from another task (or another process, when using NATS).
    let value = codec::encode(&"shipped")?;
    client.promises().resolve("order-42", value).await?;

    // Block until settled.
    let result = handle.await_result().await?;
    let status: String = codec::decode(&result)?.unwrap_or_default();
    println!("status: {status}");
    Ok(())
}
```

## First example: worker

This example registers a function and drives it with the worker loop. For a real NATS-backed worker, use `Client::connect`:

```rust
use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::codec;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let config = ClientConfig::new(
        "nats://127.0.0.1:4222",  // NATS URL: work delivery and subscriptions
        "http://127.0.0.1:8080",  // Connect-RPC HTTP URL: all SDK requests
    )
    .group("my-workers")   // worker group name
    .ttl(30_000);          // task lease TTL in ms

    let mut client = Client::connect(config).await?;

    // Register a durable function.
    client.register("process-order", |_ctx, args| async move {
        let order_id: String = codec::decode(&args[0])?.unwrap_or_default();
        println!("processing order: {order_id}");
        Ok(codec::encode(&"done")?)
    });

    // Retain the workflow/promise client before moving `client` into the worker.
    let workflows = client.workflows();

    // Start the worker in the background.
    let worker = tokio::spawn(async move { client.start().await });

    // Wait for it to subscribe, then start a workflow.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    let handle = workflows
        .start("order-ORD-999", "process-order", &"ORD-999")
        .await?;

    let result = handle.await_result().await?;
    let status: String = codec::decode(&result)?.unwrap_or_default();
    println!("result: {status}");

    worker.abort();
    Ok(())
}
```

## Request transport

The server must be started with `durable-nats connect-serve` to expose its
Connect-RPC HTTP API. All SDK requests go over HTTP; work delivery
(execute/unblock) stays on NATS. Both URLs are required:

```rust
let config = ClientConfig::new(
    "nats://127.0.0.1:4222",  // NATS URL: work delivery
    "http://127.0.0.1:8080",  // HTTP URL: all SDK requests
);
let client = Client::connect(config).await?;
```

`debug.*` requests always use NATS.

## Wire format note

All SDK calls are JSON-over-NATS. Each request is a JSON envelope:

```json
{
  "kind": "promise.create",
  "head": { "corrId": "<uuid>", "version": "2026-04-01", "workflow:origin": "<group>" },
  "data": { "id": "my-task", "timeoutAt": 9999999999999 }
}
```

The NATS transport publishes to the subject returned by
`network::publish_subject(group)`, with a `Workflow-Reply-To` inbox header,
then waits up to 30 seconds for the reply. Ordinary groups use URL-safe base64;
long groups use the bounded token described in
[Origin and worker routing](../../../../docs/routing.md).

## LocalNetwork vs networked client

| | `Client::local()` | `Client::connect(config)` |
|---|---|---|
| Needs NATS | No | Yes |
| Needs server binary | No | Yes (`connect-serve`) |
| HTTP URL required | No | Yes |
| Worker loop (`start()`) | Not supported | Supported |
| Recommended for | Unit tests | Production, integration tests |
