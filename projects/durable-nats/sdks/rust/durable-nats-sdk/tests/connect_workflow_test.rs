//! End-to-end test for the Connect-RPC HTTP transport.
//!
//! Exercises a complete workflow (step + sleep + retry) with the SDK configured
//! to send requests over HTTP via `ConnectNetwork` while consuming work over NATS.
//!
//! Requires Docker and the pre-built `durable-nats` binary.
//! Run with:
//!   cargo test --test connect_workflow_test -- --include-ignored

use std::sync::{Arc, Mutex};
use std::time::Duration;

mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn connect_http_workflow_end_to_end() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();

    use durable_nats_sdk::client::{Client, ClientConfig};
    use durable_nats_sdk::codec;
    use durable_nats_sdk::promises::CreateOptions;
    use durable_nats_sdk::retry::RetryPolicy;

    let config = ClientConfig::new(&nats_url, http_url)
        .group("connect-workflow")
        .pid("connect-workflow-pid");

    let worker_subject = format!("nats://workers.{}", config.group);
    let mut client = Client::connect(config).await.expect("connect failed");

    client.register("step1", |_ctx, args| async move {
        let n: i64 = if let Some(v) = args.first() {
            codec::decode(v).unwrap().unwrap_or(0i64)
        } else {
            0
        };
        Ok(codec::encode(&(n * 2)).unwrap())
    });

    let workflow_calls = Arc::new(Mutex::new(0u32));
    let workflow_calls_clone = workflow_calls.clone();

    let workflow_retry = RetryPolicy {
        max_attempts: 3,
        base_delay_ms: 100,
        max_delay_ms: 2_000,
        multiplier: 2.0,
        policy_id: None,
    };

    client.register_with_policy(
        "workflow",
        move |ctx, args| {
            let counter = workflow_calls_clone.clone();
            async move {
                {
                    let mut c = counter.lock().unwrap();
                    *c += 1;
                }

                let n: i64 = if let Some(v) = args.first() {
                    codec::decode(v).unwrap().unwrap_or(5i64)
                } else {
                    5
                };

                let a_val = ctx.step("step1", vec![codec::encode(&n).unwrap()]).await?;
                let a: i64 = codec::decode(&a_val).unwrap().unwrap();

                ctx.sleep(Duration::from_secs(1)).await?;

                if ctx.attempt() < 2 {
                    return Err(durable_nats_sdk::error::ClientError::NetworkError(
                        anyhow::anyhow!(
                            "connect-workflow intentional failure on attempt {}",
                            ctx.attempt()
                        ),
                    ));
                }

                Ok(codec::encode(&(a + 1)).unwrap())
            }
        },
        workflow_retry,
    );

    let promises = client.promises();
    let worker_task = tokio::spawn(async move { client.start().await });
    tokio::time::sleep(Duration::from_millis(500)).await;

    let n: i64 = 5;
    let (_, handle) = promises
        .create(
            CreateOptions::new("connect-workflow-1", i64::MAX)
                .tag("workflow:target", &worker_subject)
                .tag("workflow:fn", "workflow"),
        )
        .await
        .expect("create failed");

    let start = std::time::Instant::now();

    let result = tokio::time::timeout(Duration::from_secs(90), handle.await_result())
        .await
        .expect("timed out waiting for workflow result (90s)")
        .expect("await_result failed");

    let elapsed = start.elapsed();

    let value: i64 = codec::decode(&result).unwrap().unwrap();

    assert_eq!(value, (n * 2) + 1, "workflow result mismatch");

    assert!(
        elapsed >= Duration::from_millis(900),
        "elapsed {elapsed:?} is less than 1s - durable sleep may not have fired"
    );

    let calls = *workflow_calls.lock().unwrap();
    assert_eq!(
        calls, 4,
        "workflow should have been invoked 4 times (one suspension, then max_attempts=3), got {calls}"
    );

    worker_task.abort();
    live.close().await.expect("live harness cleanup");
}
