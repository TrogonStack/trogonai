//! Tests for `ctx.sleep(duration)`.
//!
//! The local-backend variant verifies that creating a timer promise with
//! `workflow:timer=true` and a past `timeoutAt` is immediately resolved by
//! the LocalNetwork (since the server resolves timer promises whose timeout
//! has passed at creation time).
//!
//! The Docker-backed test verifies a real 2-second durable sleep.

use durable_nats_sdk::client::Client;
use durable_nats_sdk::promises::CreateOptions;
use std::time::Duration;

mod support;

/// Create a timer promise with a past timeout_at - LocalNetwork resolves it immediately.
#[tokio::test]
async fn local_timer_promise_already_expired_resolves_immediately() {
    let client = Client::local();
    let promises = client.promises();

    let past_timeout = 1_000i64; // 1 ms past epoch - definitely expired
    let mut tags = std::collections::HashMap::new();
    tags.insert("workflow:timer".to_owned(), "true".to_owned());

    let (p, handle) = promises
        .create(CreateOptions::new("timer-past-1", past_timeout).tags(tags))
        .await
        .expect("create failed");

    // LocalNetwork should have resolved this immediately (timer + timeout_at <= now).
    assert!(
        p.is_resolved(),
        "timer promise with past timeout should be resolved; got state: {}",
        p.state
    );

    // handle.await_result should return immediately.
    let result = tokio::time::timeout(Duration::from_secs(1), handle.await_result())
        .await
        .expect("timed out - timer promise should be already settled")
        .expect("await_result failed");

    // Timer promises resolve with an empty value.
    let _ = result;
}

/// Timer promise with a far-future timeout stays pending.
#[tokio::test]
async fn local_timer_promise_future_stays_pending() {
    let client = Client::local();
    let promises = client.promises();

    let future_timeout = i64::MAX;
    let mut tags = std::collections::HashMap::new();
    tags.insert("workflow:timer".to_owned(), "true".to_owned());

    let (p, _handle) = promises
        .create(CreateOptions::new("timer-future-1", future_timeout).tags(tags))
        .await
        .expect("create failed");

    assert!(
        p.is_pending(),
        "timer promise with far-future timeout should stay pending; got: {}",
        p.state
    );
}

/// Full durable sleep via `ctx.sleep` - requires Docker.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn docker_ctx_sleep_resumes_after_2s() {
    use durable_nats_sdk::client::{Client, ClientConfig};
    use durable_nats_sdk::codec;

    let Some(live) = support::LiveHarness::start_or_skip(support::HarnessOptions::from_env()).await
    else {
        return;
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();

    let config = ClientConfig::new(&nats_url, &http_url)
        .group("sleep-test")
        .pid("sleep-pid");
    // `workflow:target` must be a `nats://` URL so the server's outbox delivery
    // (`publish_messages`) can route the execute message to the worker subject.
    // The worker subscribes to `workers.<group>`.
    let worker_subject = format!("nats://workers.{}", config.group);
    let mut client = Client::connect(config).await.expect("connect");

    client.register("sleep-fn", |ctx, _args| async move {
        ctx.sleep(Duration::from_secs(2)).await?;
        Ok(codec::encode(&"woke-up").unwrap())
    });

    // Retain a promise client before moving `client` into the worker task.
    // This lets us create the root promise AFTER the worker has subscribed to its
    // NATS subject, so the execute message the server publishes on `promise.create`
    // is not lost (plain-NATS publish is not durable - subscriber must exist first).
    let promises = client.promises();
    let worker = tokio::spawn(async move { client.start().await });

    // Give the worker time to connect to NATS and subscribe to `workers.sleep-test`.
    tokio::time::sleep(Duration::from_millis(500)).await;

    // `workflow:fn` holds the logical function name the worker uses for registry
    // lookup (see worker.rs::handle_task step 3).
    let (_, handle) = promises
        .create(
            CreateOptions::new("sleep-task-1", i64::MAX)
                .tag("workflow:target", &worker_subject)
                .tag("workflow:fn", "sleep-fn"),
        )
        .await
        .expect("create");

    let start = std::time::Instant::now();
    let result = tokio::time::timeout(Duration::from_secs(15), handle.await_result())
        .await
        .expect("timed out")
        .expect("await_result");

    let elapsed = start.elapsed();
    assert!(
        elapsed >= Duration::from_secs(2),
        "sleep too short: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "sleep too long: {elapsed:?}"
    );

    let value: String = codec::decode(&result).unwrap().unwrap();
    assert_eq!(value, "woke-up");

    worker.abort();
    live.close().await.expect("live harness cleanup");
}
