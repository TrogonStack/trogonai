//! Live proof that settlement sequence and task attempt cross the public SDK
//! surface from a real engine.
//!
//! Run with:
//!   DURABLE_NATS_LIVE_REQUIRED=1 DURABLE_NATS_E2E_BINARY=/path/to/durable-nats \
//!     cargo test --test settlement_attempt_live_test -- --ignored

use std::sync::Arc;

use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::connect_network::ConnectNetwork;
use durable_nats_sdk::network::Transport;
use durable_nats_sdk::promises::{task_acquire, CreateOptions};
use durable_nats_sdk::wire::{Task, Value};
use serde_json::json;

mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn live_engine_exposes_settlement_sequence_attempt_and_capabilities() -> anyhow::Result<()> {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return Ok(());
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();

    let client = Client::connect(
        ClientConfig::new(&nats_url, &http_url)
            .group("settlement-attempt")
            .pid("settlement-attempt-pid"),
    )
    .await?;

    let info = client.engine_info().await?;
    assert!(info.supports("promise.settlement_sequence.v1"));
    assert!(info.supports("task.attempt.v1"));

    let promises = client.promises();
    let (first, _) = promises
        .create(CreateOptions::new("live-settlement-1", i64::MAX))
        .await?;
    assert_eq!(first.settlement_seq, None);

    let settled = promises.resolve(&first.id, Value::default()).await?;
    assert_eq!(settled.settlement_seq, Some(1));

    let (second, _) = promises
        .create(CreateOptions::new("live-settlement-2", i64::MAX))
        .await?;
    let settled = promises.resolve(&second.id, Value::default()).await?;
    assert_eq!(settled.settlement_seq, Some(2));

    let (root, _) = promises
        .create(
            CreateOptions::new("live-attempt-1", i64::MAX)
                .tag("workflow:target", "nats://workers/settlement-attempt"),
        )
        .await?;

    let network = Arc::new(ConnectNetwork::new(
        &nats_url,
        "settlement-attempt",
        &http_url,
    ));
    let transport = Arc::new(Transport::new(network, "settlement-attempt"));
    let response = transport.send("task.get", json!({ "id": root.id })).await?;
    assert!(response.data["task"].get("attempt").is_none());
    let version = response.data["task"]["version"].as_i64().unwrap() as i32;

    let (acquired, _) = task_acquire(&transport, &root.id, version, "live-pid", 30_000).await?;
    assert_eq!(acquired.attempt, Some(1));

    let response = transport.send("task.get", json!({ "id": root.id })).await?;
    let stored: Task = serde_json::from_value(response.data["task"].clone())?;
    assert_eq!(stored.attempt, Some(1));

    live.close().await?;
    Ok(())
}
