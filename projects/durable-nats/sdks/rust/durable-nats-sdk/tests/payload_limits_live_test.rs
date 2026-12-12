//! Live payload-limit proofs against a real broker and engine.
//!
//! Run with:
//!   DURABLE_NATS_LIVE_REQUIRED=1 DURABLE_NATS_E2E_BINARY=/path/to/durable-nats \
//!     cargo test --test payload_limits_live_test -- --include-ignored

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::codec;
use durable_nats_sdk::error::{ClientError, PayloadLimitKind, PAYLOAD_TOO_LARGE_CODE};
use durable_nats_sdk::network::{NatsNetwork, Transport};
use durable_nats_sdk::promises::PromiseClient;
use durable_nats_sdk::wire::Value;
use serde_json::json;
use tokio::sync::Notify;

mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

fn live_client(nats_url: &str, http_url: &str, group: &str) -> ClientConfig {
    ClientConfig::new(nats_url, http_url)
        .group(group)
        .pid(format!("{group}-pid"))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn live_nats_oversized_start_is_refused_before_publish() -> anyhow::Result<()> {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return Ok(());
    };
    let nats_url = live.nats_url().to_owned();
    let group = "payload-limit-live-start";
    let network = Arc::new(NatsNetwork::connect(&nats_url, group).await?);
    let client = Client::with_network(live_client(&nats_url, &live.http_url(), group), network);

    let started = Instant::now();
    let error = match client
        .workflows()
        .start(
            "live-oversized-start",
            "noop",
            &json!({"blob": "x".repeat(900_000)}),
        )
        .await
    {
        Ok(_) => panic!("oversized start must be refused"),
        Err(error) => error,
    };
    assert!(started.elapsed() < Duration::from_secs(5), "{error}");
    assert!(matches!(
        error,
        ClientError::PayloadTooLarge {
            kind: PayloadLimitKind::Transport,
            ..
        }
    ));

    let missing = client.promises().get("live-oversized-start").await;
    assert!(
        matches!(missing, Err(ClientError::ServerError { code: 404, .. })),
        "{missing:?}"
    );

    live.close().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn live_worker_oversized_result_is_settled_rejected() -> anyhow::Result<()> {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return Ok(());
    };
    let nats_url = live.nats_url().to_owned();
    let group = "payload-limit-live-worker";
    let network = Arc::new(NatsNetwork::connect(&nats_url, group).await?);
    let mut client = Client::with_network(
        live_client(&nats_url, &live.http_url(), group),
        network.clone(),
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let handler_calls = calls.clone();
    client.register("big", move |_ctx, _args| {
        let calls = handler_calls.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            codec::encode(&"x".repeat(900_000))
        }
    });
    let client = Arc::new(client);

    let handle = client
        .workflows()
        .start("live-oversized-result", "big", &json!({}))
        .await?;
    let shutdown = Arc::new(Notify::new());
    let worker_client = client.clone();
    let worker_shutdown = shutdown.clone();
    let worker = tokio::spawn(async move {
        worker_client
            .start_until(async move { worker_shutdown.notified().await })
            .await
    });

    let error = tokio::time::timeout(Duration::from_secs(30), handle.await_result())
        .await
        .expect("worker did not settle the oversized result")
        .expect_err("oversized result must reject");
    assert!(matches!(
        error,
        ClientError::PayloadTooLarge {
            kind: PayloadLimitKind::Transport,
            ..
        }
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let transport = Arc::new(Transport::new(network, group));
    let promise = PromiseClient::new(transport)
        .get("live-oversized-result")
        .await?;
    assert_eq!(promise.state, "rejected");
    let value: Value = promise.value;
    let data = value.data.as_deref().expect("compact rejection data");
    let decoded: serde_json::Value = serde_json::from_str(data)?;
    assert_eq!(decoded["code"], PAYLOAD_TOO_LARGE_CODE);
    assert_eq!(decoded["operation"], "task.fulfill");
    assert!(!data.contains(&"x".repeat(900_000)));

    shutdown.notify_one();
    tokio::time::timeout(Duration::from_secs(10), worker)
        .await
        .expect("worker did not stop")??;
    live.close().await?;
    Ok(())
}
