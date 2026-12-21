//! Schedule client integration tests.
//!
//! Tests that don't need real time-ticks run via `LocalNetwork`.
//! The Docker test verifies that a schedule actually creates a promise on the server.

use durable_nats_sdk::client::Client;
use durable_nats_sdk::schedules::ScheduleCreateOptions;
use std::time::Duration;

mod support;

// ─── Local (no Docker) ───────────────────────────────────────────────────────

#[tokio::test]
async fn local_schedule_create_and_delete() {
    let client = Client::local();
    let schedules = client.schedules();

    let sched = schedules
        .create(ScheduleCreateOptions::new(
            "test-sched-1",
            "* * * * *",
            "test-promise-{ts}",
            i64::MAX,
        ))
        .await
        .expect("create failed");

    assert_eq!(sched.id, "test-sched-1");

    // Delete should succeed.
    schedules
        .delete("test-sched-1")
        .await
        .expect("delete failed");
}

#[tokio::test]
async fn local_schedule_get_returns_not_found() {
    let client = Client::local();
    let err = client
        .schedules()
        .get("nonexistent-schedule")
        .await
        .expect_err("expected error");

    assert!(
        matches!(
            err,
            durable_nats_sdk::error::ClientError::ServerError { code: 404, .. }
        ),
        "got: {err:?}"
    );
}

// ─── LocalNetwork cron tick delivery ─────────────────────────────────────────

/// Verify that the cron task spawned by `schedule.create` fires using a
/// `MockClock`. We advance the clock to the next cron boundary and assert a
/// promise is created in the local state machine.
#[tokio::test]
async fn local_schedule_cron_tick_fires_with_mock_clock() {
    use durable_nats_sdk::local_network::{LocalNetwork, MockClock};
    use durable_nats_sdk::network::Transport;
    use durable_nats_sdk::promises::PromiseClient;
    use durable_nats_sdk::schedules::{ScheduleClient, ScheduleCreateOptions};
    use std::sync::Arc;

    // Start the mock clock at 2025-01-01 00:00:30 UTC (30s into the minute).
    // The next "* * * * *" tick is at 2025-01-01 00:01:00 UTC.
    let start_ms: i64 = 1_735_689_630_000; // 2025-01-01T00:00:30Z in ms

    let (clock, handle) = MockClock::new(start_ms);
    let network = Arc::new(LocalNetwork::with_clock(Arc::new(clock)));
    let transport = Arc::new(Transport::new(network, "local"));

    let schedules = ScheduleClient::new(transport.clone());
    let promises = PromiseClient::new(transport.clone());

    // Use a promise timeout far in the future so the created promise is pending.
    let future_timeout = i64::MAX;

    schedules
        .create(ScheduleCreateOptions::new(
            "mock-clock-sched",
            "* * * * *",
            "mock-clock-promise-{ts}",
            future_timeout,
        ))
        .await
        .expect("schedule create failed");

    // Yield several times to the Tokio scheduler so the spawned cron task
    // starts and reaches its `clock.sleep_until_ms(...)` await point (where
    // it blocks on `rx.changed().await`) before we advance the mock clock.
    // Without this the task might see the already-advanced time and compute
    // the wrong next tick.
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }

    // Advance the clock to just past the next minute boundary.
    // 2025-01-01 00:01:00 UTC = 1_735_689_660_000 ms
    let next_minute_ms: i64 = 1_735_689_660_000;
    handle.advance_to_ms(next_minute_ms + 1);

    // Wait briefly for the cron task to wake and create the promise.
    let start = std::time::Instant::now();
    let deadline = std::time::Duration::from_secs(5);
    let expected_id = format!("mock-clock-promise-{}", next_minute_ms + 1);

    loop {
        if promises.get(&expected_id).await.is_ok() {
            break;
        }
        if start.elapsed() >= deadline {
            panic!(
                "cron task did not create promise '{}' within {:?}",
                expected_id, deadline
            );
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    let p = promises.get(&expected_id).await.expect("get promise");
    assert!(
        p.is_pending(),
        "created promise should be pending; got: {}",
        p.state
    );
}

// ─── Docker (real server) ────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn docker_schedule_creates_promise_on_tick() {
    use durable_nats_sdk::client::{Client, ClientConfig};

    let Some(live) = support::LiveHarness::start_or_skip(support::HarnessOptions::from_env()).await
    else {
        return;
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();
    let mut client = Client::connect(ClientConfig::new(&nats_url, &http_url).group("sched-test"))
        .await
        .expect("connect");
    let invocations = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let counted = invocations.clone();
    client.register("scheduled-function", move |_, _| {
        let counted = counted.clone();
        async move {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            durable_nats_sdk::codec::encode(&"scheduled outcome")
        }
    });
    let schedules = client.schedules();
    let promises = client.promises();
    let worker = tokio::spawn(async move { client.start().await });

    let mut peer = Client::connect(ClientConfig::new(&nats_url, &http_url).group("sched-peer"))
        .await
        .unwrap();
    peer.register("scheduled-function", |_, _| async move {
        durable_nats_sdk::codec::encode(&"second scheduled outcome")
    });
    let peer_schedules = peer.schedules();
    let peer_promises = peer.promises();
    let peer_worker = tokio::spawn(async move { peer.start().await });
    let due = chrono::Utc::now() + chrono::Duration::seconds(3);
    let cron = format!("{} * * * * *", due.format("%S"));

    let sched = schedules
        .create(
            ScheduleCreateOptions::new("e2e-sched-1", &cron, "e2e-promise-{{.timestamp}}", 30_000)
                .promise_tag("workflow:target", "nats://workers.sched-test")
                .promise_tag("workflow:fn", "scheduled-function"),
        )
        .await
        .expect("schedule create failed");
    let peer_sched = peer_schedules
        .create(
            ScheduleCreateOptions::new("e2e-sched-1", &cron, "e2e-promise-{{.timestamp}}", 30_000)
                .promise_tag("workflow:target", "nats://workers.sched-peer")
                .promise_tag("workflow:fn", "scheduled-function"),
        )
        .await
        .unwrap();
    assert_eq!(peer_sched.next_run_at, sched.next_run_at);

    assert_eq!(sched.id, "e2e-sched-1");

    // Verify we can fetch the schedule back.
    let fetched = schedules
        .get("e2e-sched-1")
        .await
        .expect("schedule get failed");
    assert_eq!(fetched.id, "e2e-sched-1");

    let expected_id = format!("e2e-promise-{}", sched.next_run_at);
    let completed = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let Ok(promise) = promises.get(&expected_id).await {
                if promise.is_resolved() {
                    if let Ok(peer_promise) = peer_promises.get(&expected_id).await {
                        if peer_promise.is_resolved() {
                            break (promise, peer_promise);
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let foreign = Client::connect(ClientConfig::new(&nats_url, &http_url).group(&expected_id))
        .await
        .unwrap();
    let misplaced = foreign.promises().get(&expected_id).await;
    let last = promises.get(&expected_id).await;
    let peer_last = peer_promises.get(&expected_id).await;
    schedules.delete("e2e-sched-1").await.unwrap();
    peer_schedules.delete("e2e-sched-1").await.unwrap();
    worker.abort();
    let _ = worker.await;
    peer_worker.abort();
    let _ = peer_worker.await;

    assert!(
        matches!(
            misplaced,
            Err(durable_nats_sdk::error::ClientError::ServerError { code: 404, .. })
        ),
        "cron output must stay in the schedule origin: {misplaced:?}"
    );
    let (completed, peer_completed) = completed.unwrap_or_else(|e| {
        panic!(
            "scheduled functions must run without debug ticks: {e}; first={last:?}; second={peer_last:?}; invocations={}",
            invocations.load(std::sync::atomic::Ordering::SeqCst)
        )
    });
    assert_eq!(
        durable_nats_sdk::codec::decode::<String>(&completed.value).unwrap(),
        Some("scheduled outcome".to_owned())
    );
    assert!(invocations.load(std::sync::atomic::Ordering::SeqCst) > 0);
    assert_eq!(
        durable_nats_sdk::codec::decode::<String>(&peer_completed.value).unwrap(),
        Some("second scheduled outcome".to_owned())
    );
    live.close().await.expect("live harness cleanup");
}
