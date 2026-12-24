//! Real-server durable workflow end-to-end test.
//!
//! Exercises:
//!   - `ctx.step("step1", n)` - doubles n (inline child, always succeeds).
//!   - `ctx.sleep(1s)` - durable sleep that must survive a re-delivery.
//!   - The workflow itself is registered with a 3-attempt retry policy and
//!     uses `ctx.attempt()` to fail on the first two attempts and succeed on
//!     the third. This proves per-function retry at the root-task level.
//!   - Final result == `(n * 2) + 1`.
//!   - Elapsed time >= 1 second (proves the sleep ran durably on the first attempt).
//!   - Total workflow invocations == 4 (one run suspends at the sleep, then three attempts).
//!
//! Design note on inline child retry:
//!   When a child runs inline via `ctx.step`, its promise is persisted on the server.
//!   If the child fails and is cached as "rejected", a workflow retry will replay
//!   that cached rejection immediately - so inline children cannot be independently
//!   retried within a workflow retry. Retry at the individual-child level is only
//!   supported when the child is dispatched as a root task (separate execute message).
//!   This test correctly demonstrates retry at the root-task (workflow) level.
//!
//! Requires Docker and the pre-built `durable-nats` binary.
//! Run with:
//!   cargo test --test real_workflow_test -- --include-ignored

use std::sync::{Arc, Mutex};
use std::time::Duration;

mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn real_workflow_chained_run_sleep_retry() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();

    use durable_nats_sdk::client::{Client, ClientConfig};
    use durable_nats_sdk::codec;
    use durable_nats_sdk::promises::CreateOptions;
    use durable_nats_sdk::retry::RetryPolicy;

    let config = ClientConfig::new(&nats_url, &http_url)
        .group("real-workflow")
        .pid("real-workflow-pid");

    let worker_subject = format!("nats://workers.{}", config.group);
    let mut client = Client::connect(config).await.expect("connect failed");

    // step1: doubles its argument. No retry needed (always succeeds).
    client.register("step1", |_ctx, args| async move {
        let n: i64 = if let Some(v) = args.first() {
            codec::decode(v).unwrap().unwrap_or(0i64)
        } else {
            0
        };
        Ok(codec::encode(&(n * 2)).unwrap())
    });

    // workflow: registered with a 3-attempt retry policy.
    //
    // On attempt 0 and 1 the function raises after running step1 + sleep so
    // that the retry machinery of the server is exercised. On attempt 2 the
    // function returns `(n*2) + 1`.
    //
    // When retried, the engine replays step1 and sleep from cache (already
    // settled), so the additional latency is minimal - only the first run
    // incurs the 1-second sleep.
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

                // Durable sleep - only actually sleeps on the first attempt;
                // subsequent retries replay the settled timer promise.
                ctx.sleep(Duration::from_secs(1)).await?;

                // Fail on attempts 0 and 1, succeed on attempt 2.
                // ctx.attempt() counts failed attempts; the suspension does not count.
                if ctx.attempt() < 2 {
                    return Err(durable_nats_sdk::error::ClientError::NetworkError(
                        anyhow::anyhow!(
                            "workflow intentional failure on attempt {}",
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
            CreateOptions::new("real-workflow-1", i64::MAX)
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

    // (5 * 2) + 1 = 11
    assert_eq!(value, (n * 2) + 1, "workflow result mismatch");

    // The durable sleep must have run for at least ~1 second on the first attempt.
    assert!(
        elapsed >= Duration::from_millis(900),
        "elapsed {elapsed:?} is less than 1s - durable sleep may not have fired"
    );

    // One run suspends at the sleep, then 2 failures + 1 success.
    let calls = *workflow_calls.lock().unwrap();
    assert_eq!(
        calls, 4,
        "workflow should have been invoked 4 times (one suspension, then max_attempts=3), got {calls}"
    );

    worker_task.abort();
    live.close().await.expect("live harness cleanup");
}
