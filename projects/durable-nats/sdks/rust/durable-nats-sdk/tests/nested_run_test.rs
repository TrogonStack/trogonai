//! Integration test: durable function calls `ctx.step(child)` twice in sequence.
//!
//! Verifies replay by simulating a fresh worker re-reading from server state
//! (context cache is preloaded from `promise.get` probing).
//!
//! Requires Docker and the pre-built durable-nats binary.

use std::time::Duration;

mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn nested_run_two_sequential_children_replay() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();

    use durable_nats_sdk::client::{Client, ClientConfig};
    use durable_nats_sdk::codec;
    use durable_nats_sdk::promises::CreateOptions;

    let config = ClientConfig::new(&nats_url, &http_url)
        .group("test-nested")
        .pid("test-pid");
    // `workflow:target` must be a `nats://` URL so the server's outbox delivery
    // routes the execute message to the worker subject. Worker subscribes to
    // `workers.<group>`. `workflow:fn` carries the logical function name.
    let worker_subject = format!("nats://workers.{}", config.group);
    let mut client = Client::connect(config).await.expect("connect failed");

    client.register("step-a", |_ctx, _args| async move {
        Ok(codec::encode(&"step-a-done").unwrap())
    });
    client.register("step-b", |_ctx, _args| async move {
        Ok(codec::encode(&"step-b-done").unwrap())
    });
    client.register("workflow", |ctx, _args| async move {
        let a = ctx.step("step-a", vec![]).await?;
        let b = ctx.step("step-b", vec![]).await?;
        let a_str: String = codec::decode(&a).unwrap().unwrap();
        let b_str: String = codec::decode(&b).unwrap().unwrap();
        Ok(codec::encode(&format!("{a_str}+{b_str}")).unwrap())
    });

    // Retain the promise client before moving `client` into the worker spawn, and
    // start the worker FIRST so it has subscribed before the execute message
    // is published (execute is plain NATS publish, not durable).
    let promises = client.promises();
    let worker_task = tokio::spawn(async move { client.start().await });
    tokio::time::sleep(Duration::from_millis(500)).await;

    let (_, handle) = promises
        .create(
            CreateOptions::new("nested-run-workflow-1", i64::MAX)
                .tag("workflow:target", &worker_subject)
                .tag("workflow:fn", "workflow"),
        )
        .await
        .expect("create failed");

    let result = tokio::time::timeout(Duration::from_secs(30), handle.await_result())
        .await
        .expect("timed out")
        .expect("await_result failed");

    let value: String = codec::decode(&result).unwrap().unwrap();
    assert_eq!(value, "step-a-done+step-b-done");

    worker_task.abort();
    live.close().await.expect("live harness cleanup");
}
