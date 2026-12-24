//! Tests for the heartbeat loop behaviour.
//!
//! These tests validate the heartbeat module logic in isolation by driving the
//! `task.heartbeat` wire call through `LocalNetwork`, which accepts the request
//! and returns a 200.

use durable_nats_sdk::local_network::LocalNetwork;
use durable_nats_sdk::network::Transport;
use durable_nats_sdk::promises::task_heartbeat;
use durable_nats_sdk::wire::HeartbeatItem;
use std::sync::Arc;

mod support;

fn local_transport() -> Arc<Transport> {
    Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "local"))
}

#[tokio::test]
async fn heartbeat_call_succeeds_on_local_network() {
    let transport = local_transport();
    let items = vec![HeartbeatItem {
        id: "task-1".to_owned(),
        version: 1,
    }];
    task_heartbeat(&transport, "test-pid", items)
        .await
        .expect("heartbeat should succeed on local network");
}

#[tokio::test]
async fn heartbeat_with_multiple_tasks() {
    let transport = local_transport();
    let items = vec![
        HeartbeatItem {
            id: "task-a".to_owned(),
            version: 1,
        },
        HeartbeatItem {
            id: "task-b".to_owned(),
            version: 3,
        },
        HeartbeatItem {
            id: "task-c".to_owned(),
            version: 7,
        },
    ];
    task_heartbeat(&transport, "pid-multi", items)
        .await
        .expect("multi-task heartbeat should succeed");
}

#[tokio::test]
async fn heartbeat_empty_tasks_succeeds() {
    let transport = local_transport();
    task_heartbeat(&transport, "pid-empty", vec![])
        .await
        .expect("empty heartbeat should succeed");
}

/// Heartbeat keeps a long-running task's lease alive.
///
/// Runs a function that sleeps 4 seconds (well past the 2-second TTL) and
/// asserts it still fulfils its promise - proving the worker's heartbeat loop
/// renews the lease before the server times the task out.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn heartbeat_keeps_lease_alive_during_long_task() {
    use durable_nats_sdk::client::{Client, ClientConfig};
    use durable_nats_sdk::codec;
    use durable_nats_sdk::promises::CreateOptions;
    use std::time::Duration;

    let Some(live) = support::LiveHarness::start_or_skip(support::HarnessOptions::from_env()).await
    else {
        return;
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();

    let config = ClientConfig::new(&nats_url, &http_url)
        .group("heartbeat-test")
        .pid("hb-pid");
    let worker_subject = format!("nats://workers.{}", config.group);

    let mut client = Client::connect(config).await.expect("connect");

    client.register("slow-fn", |_ctx, _args| async move {
        tokio::time::sleep(Duration::from_secs(4)).await;
        Ok(codec::encode(&"done").unwrap())
    });

    let promises = client.promises();
    let worker = tokio::spawn(async move { client.start().await });
    tokio::time::sleep(Duration::from_millis(500)).await;

    let (_, handle) = promises
        .create(
            CreateOptions::new("slow-task-1", i64::MAX)
                .tag("workflow:target", &worker_subject)
                .tag("workflow:fn", "slow-fn"),
        )
        .await
        .expect("create");

    let start = std::time::Instant::now();
    let result = tokio::time::timeout(Duration::from_secs(20), handle.await_result())
        .await
        .expect("timed out")
        .expect("await_result");

    let elapsed = start.elapsed();
    assert!(
        elapsed >= Duration::from_secs(4),
        "slow fn finished too fast: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(15),
        "slow fn never finished - lease was lost: {elapsed:?}"
    );

    let value: String = codec::decode(&result).unwrap().unwrap();
    assert_eq!(value, "done");

    worker.abort();
    live.close().await.expect("live harness cleanup");
}
