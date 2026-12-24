//! Tests verifying that the NATS connection is established lazily.
//!
//! These tests require Docker and the pre-built `durable-nats` binary and are
//! tagged `#[ignore]`.  Run with:
//!   cargo test --test lazy_nats_test -- --include-ignored --test-threads=1

use std::time::Duration;

mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

/// Pure-HTTP client with a bogus NATS URL completes promise lifecycle and
/// `await_result` via the poll backstop.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn bogus_nats_http_client_succeeds() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let http_url = live.http_url();

    use durable_nats_sdk::client::{Client, ClientConfig};
    use durable_nats_sdk::codec;
    use durable_nats_sdk::promises::CreateOptions;

    let bogus_nats_url = "nats://127.0.0.1:1";

    let config = ClientConfig::new(bogus_nats_url, &http_url)
        .group("lazy-nats-test")
        .pid("lazy-nats-test-pid");

    let client = Client::connect(config)
        .await
        .expect("connect must succeed even with bogus NATS url");
    let promises = client.promises();

    let encoded = codec::encode(&42i64).expect("encode");
    let (promise, handle) = promises
        .create(CreateOptions::new("lazy-nats-promise-1", i64::MAX).param(encoded))
        .await
        .expect("promise.create must succeed over HTTP");

    let fetched = promises
        .get(&promise.id)
        .await
        .expect("promise.get must succeed over HTTP");
    assert_eq!(fetched.id, promise.id);

    promises
        .resolve(&promise.id, codec::encode(&99i64).expect("encode result"))
        .await
        .expect("promise.settle must succeed over HTTP");

    let result = tokio::time::timeout(Duration::from_secs(30), handle.await_result())
        .await
        .expect("await_result timed out")
        .expect("await_result must succeed via poll backstop");

    let value: i64 = codec::decode(&result)
        .expect("decode")
        .expect("value present");
    assert_eq!(value, 99i64);

    live.close().await.expect("live harness cleanup");
}

/// Worker `start()` with a bogus NATS URL surfaces a connection error
/// immediately.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn bogus_nats_worker_start_returns_error() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let http_url = live.http_url();

    use durable_nats_sdk::client::{Client, ClientConfig};

    let bogus_nats_url = "nats://127.0.0.1:1";

    let config = ClientConfig::new(bogus_nats_url, &http_url)
        .group("lazy-nats-worker-test")
        .pid("lazy-nats-worker-test-pid");

    let client = Client::connect(config)
        .await
        .expect("connect must succeed even with bogus NATS url");

    let err = client
        .start()
        .await
        .expect_err("worker start must fail with bogus NATS url");
    let err_str = err.to_string();
    assert!(
        err_str.contains("nats://127.0.0.1:1") || err_str.to_lowercase().contains("connect"),
        "error should mention the NATS url or 'connect', got: {err_str}"
    );

    live.close().await.expect("live harness cleanup");
}
