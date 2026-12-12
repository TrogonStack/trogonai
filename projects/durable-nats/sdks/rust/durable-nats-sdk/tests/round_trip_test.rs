//! Integration round-trip test.
//!
//! Requires:
//!   - Docker available.
//!   - The `durable-nats` binary built in the parent project.
//!
//! Run with:
//!   cargo test -- --ignored round_trip

use std::time::Duration;

mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn round_trip_create_resolve_await() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();

    // Build SDK client
    let config = durable_nats_sdk::client::ClientConfig::new(&nats_url, &http_url)
        .group("test")
        .pid("test-pid-1");

    let client = durable_nats_sdk::client::Client::connect(config)
        .await
        .expect("SDK connect failed");

    let promises = client.promises();

    // 1. Create a promise
    let promise_id = format!("round-trip-{}", rand_hex());
    let (created, handle) = promises
        .create(durable_nats_sdk::promises::CreateOptions::new(
            &promise_id,
            i64::MAX,
        ))
        .await
        .expect("promise.create failed");

    assert_eq!(created.id, promise_id);
    assert!(
        created.is_pending(),
        "newly created promise should be pending"
    );

    // 2. Resolve the promise
    let resolved_value = durable_nats_sdk::wire::Value {
        headers: None,
        data: Some("dGVzdA==".to_owned()), // base64("test")
    };
    let settled = promises
        .resolve(&promise_id, resolved_value.clone())
        .await
        .expect("promise.resolve failed");

    assert!(
        settled.is_resolved(),
        "promise should be resolved after settle"
    );

    // 3. Await the handle - should return immediately since it's already settled
    let result = tokio::time::timeout(Duration::from_secs(10), handle.await_result())
        .await
        .expect("await_result timed out")
        .expect("await_result returned error");

    assert_eq!(
        result.data, resolved_value.data,
        "resolved value should match"
    );

    // 4. Verify get returns the settled promise
    let fetched = promises.get(&promise_id).await.expect("promise.get failed");
    assert_eq!(fetched.id, promise_id);
    assert!(fetched.is_resolved());

    live.close().await.expect("live harness cleanup");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn create_and_reject() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();

    let config =
        durable_nats_sdk::client::ClientConfig::new(&nats_url, &http_url).group("test-reject");
    let client = durable_nats_sdk::client::Client::connect(config)
        .await
        .expect("connect failed");

    let promise_id = format!("reject-{}", rand_hex());
    let (_, handle) = client
        .promises()
        .create(durable_nats_sdk::promises::CreateOptions::new(
            &promise_id,
            i64::MAX,
        ))
        .await
        .expect("create failed");

    client
        .promises()
        .reject(&promise_id, durable_nats_sdk::wire::Value::default())
        .await
        .expect("reject failed");

    let err = tokio::time::timeout(Duration::from_secs(10), handle.await_result())
        .await
        .expect("timed out")
        .expect_err("expected rejection error");

    assert!(
        matches!(err, durable_nats_sdk::error::ClientError::Rejected(_)),
        "expected Rejected error, got: {err:?}"
    );

    live.close().await.expect("live harness cleanup");
}

fn rand_hex() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    format!("{:08x}", t)
}
