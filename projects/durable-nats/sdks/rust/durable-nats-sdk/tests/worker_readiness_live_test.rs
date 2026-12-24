use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::codec;
use durable_nats_sdk::engine::ENGINE_INFO_CAPABILITY;
use durable_nats_sdk::worker::{WorkerClosedReason, WorkerReadiness, WorkerTransport};
use serde_json::json;
use tokio::sync::Notify;

mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

async fn wait_for_engine(nats_url: &str, http_url: &str) {
    let probe = Client::connect(
        ClientConfig::new(nats_url, http_url)
            .group("readiness-probe")
            .pid("probe"),
    )
    .await
    .expect("probe client");
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if probe.engine_info().await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("engine did not become ready");
}

async fn wait_for_readiness(client: &Client, expected: WorkerReadiness) {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if client.readiness() == expected {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("readiness did not become {expected:?}"));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires NATS and a pre-built durable-nats binary"]
async fn engine_restart_recovers_readiness_on_the_same_worker() -> anyhow::Result<()> {
    let Some(mut live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return Ok(());
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();
    wait_for_engine(&nats_url, &http_url).await;

    let suffix = format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let group = format!("readiness-{suffix}");
    let mut client = Client::connect(
        ClientConfig::new(&nats_url, &http_url)
            .group(group)
            .pid("readiness-worker")
            .ttl(1_000)
            .required_capabilities([ENGINE_INFO_CAPABILITY]),
    )
    .await?;
    client.register("work", |_ctx, _args| async move { codec::encode(&"done") });
    let client = Arc::new(client);

    let shutdown = Arc::new(Notify::new());
    let worker_client = client.clone();
    let worker_shutdown = shutdown.clone();
    let worker = tokio::spawn(async move {
        worker_client
            .start_until(async move { worker_shutdown.notified().await })
            .await
    });
    wait_for_readiness(&client, WorkerReadiness::Healthy).await;

    live.stop_engine().await?;
    wait_for_readiness(
        &client,
        WorkerReadiness::Degraded {
            transport: WorkerTransport::Request,
        },
    )
    .await;

    live.start_engine().await?;
    wait_for_engine(&nats_url, &http_url).await;
    wait_for_readiness(&client, WorkerReadiness::Healthy).await;

    let handle = client
        .workflows()
        .start("readiness-live-run", "work", &json!({}))
        .await?;
    let result = tokio::time::timeout(Duration::from_secs(30), handle.await_result())
        .await
        .expect("workflow did not finish")?;
    let result: String = codec::decode(&result)?.expect("workflow value");
    assert_eq!(result, "done");

    shutdown.notify_one();
    tokio::time::timeout(Duration::from_secs(10), worker)
        .await
        .expect("worker did not stop")??;
    assert_eq!(
        client.readiness(),
        WorkerReadiness::Closed {
            reason: WorkerClosedReason::Stopped
        }
    );

    live.close().await?;
    Ok(())
}
