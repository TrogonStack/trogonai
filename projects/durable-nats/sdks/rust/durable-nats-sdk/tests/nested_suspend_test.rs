//! Integration test: a nested inline step that waits on a durable timer.
//!
//! A child is a promise, not a task, so the wait must suspend the root task
//! the worker holds. Suspending under the child's id is a 404 on the real
//! server.
//!
//! Requires Docker and the pre-built durable-nats binary.

use std::time::Duration;

mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn nested_step_waiting_on_a_timer_suspends_the_root_task() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();

    use durable_nats_sdk::client::{Client, ClientConfig};
    use durable_nats_sdk::codec;
    use durable_nats_sdk::promises::CreateOptions;

    let config = ClientConfig::new(&nats_url, &http_url)
        .group("test-nested-suspend")
        .pid("test-pid");
    let worker_subject = format!("nats://workers.{}", config.group);
    let mut client = Client::connect(config).await.expect("connect failed");

    client.register("waiting-step", |ctx, _args| async move {
        ctx.sleep(Duration::from_secs(1)).await?;
        Ok(codec::encode(&"woke-up").unwrap())
    });
    client.register("workflow", |ctx, _args| async move {
        ctx.step("waiting-step", vec![]).await
    });

    let promises = client.promises();
    let worker_task = tokio::spawn(async move { client.start().await });
    tokio::time::sleep(Duration::from_millis(500)).await;

    let (_, handle) = promises
        .create(
            CreateOptions::new("nested-suspend-workflow-1", i64::MAX)
                .tag("workflow:target", &worker_subject)
                .tag("workflow:fn", "workflow"),
        )
        .await
        .expect("create failed");

    let result = tokio::time::timeout(Duration::from_secs(20), handle.await_result())
        .await
        .expect("timed out")
        .expect("await_result failed");

    let value: String = codec::decode(&result).unwrap().unwrap();
    assert_eq!(value, "woke-up");

    worker_task.abort();
    live.close().await.expect("live harness cleanup");
}
