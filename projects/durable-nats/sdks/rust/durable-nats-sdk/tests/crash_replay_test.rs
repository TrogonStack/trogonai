//! End-to-end crash + replay test.
//!
//! Proves that:
//!
//! 1. Killing a worker mid-workflow does NOT re-execute already-settled children.
//! 2. The server re-delivers the execute message to a fresh worker once the
//!    original lease expires (after TTL ms).
//! 3. The fresh worker replays, skips the settled child (step_a), executes the
//!    unsettled child (step_b), and completes correctly.
//!
//! Requires Docker and the pre-built durable-nats binary. Run with:
//!
//!   cargo test --test crash_replay_test -- --include-ignored
//!
//! from `sdks/rust/durable-nats-sdk/`.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::codec;
use durable_nats_sdk::promises::CreateOptions;

mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

// TTL is short so the server re-delivers the task quickly after the worker dies.
// When the lease expires the server transitions the task back to "pending" and
// re-sends an execute message to any available worker.
const TTL_MS: i64 = 2_000;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn worker_crash_does_not_re_execute_settled_children() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();

    // Counters track how many times each step function is actually invoked.
    let step_a_count = Arc::new(AtomicU32::new(0));
    let step_b_count = Arc::new(AtomicU32::new(0));

    // Notifier: step_a fires this when it completes so the test can abort worker A.
    let step_a_done = Arc::new(tokio::sync::Notify::new());

    // ── Worker A ───────────────────────────────────────────────────────────────

    let config_a = ClientConfig::new(&nats_url, &http_url)
        .group("crash-test")
        .pid("worker-a")
        .ttl(TTL_MS);
    let worker_subject = format!("nats://workers.{}", config_a.group);

    let mut r_a = Client::connect(config_a)
        .await
        .expect("worker A connect failed");

    let count_a = step_a_count.clone();
    let notify_done = step_a_done.clone();
    r_a.register("step-a", move |_ctx, _args| {
        let count = count_a.clone();
        let notify = notify_done.clone();
        async move {
            count.fetch_add(1, Ordering::SeqCst);
            // Signal the test that step_a has executed and is about to return.
            notify.notify_one();
            Ok(codec::encode(&"step-a-done").unwrap())
        }
    });

    let count_b_a = step_b_count.clone();
    r_a.register("step-b", move |_ctx, _args| {
        let count = count_b_a.clone();
        async move {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(codec::encode(&"step-b-done").unwrap())
        }
    });

    r_a.register("workflow", |ctx, _args| async move {
        let a = ctx.step("step-a", vec![]).await?;
        // Non-durable sleep: gives the test a reliable 600 ms window to abort
        // this worker after step_a resolves but before step_b begins.
        tokio::time::sleep(Duration::from_millis(600)).await;
        let b = ctx.step("step-b", vec![]).await?;
        let a_str: String = codec::decode(&a).unwrap().unwrap_or_default();
        let b_str: String = codec::decode(&b).unwrap().unwrap_or_default();
        Ok(codec::encode(&format!("{a_str}+{b_str}")).unwrap())
    });

    // Retain a promise client before moving `r_a` into the worker spawn.
    let promises_a = r_a.promises();
    let worker_a_task = tokio::spawn(async move { r_a.start().await });
    // Let worker A subscribe before creating the root promise.
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Create the root workflow promise.
    let workflow_id = "crash-replay-workflow-1";
    let (_, handle) = promises_a
        .create(
            CreateOptions::new(workflow_id, i64::MAX)
                .tag("workflow:target", &worker_subject)
                .tag("workflow:fn", "workflow"),
        )
        .await
        .expect("create workflow promise failed");

    // ── Crash worker A after step_a settles ───────────────────────────────────

    // step_a's child promise ID is <workflow_id>/0 (seq=0, first child).
    // step_b's child promise ID is <workflow_id>/1 (seq=1, second child).
    let step_a_child_id = format!("{workflow_id}/0");
    let step_b_child_id = format!("{workflow_id}/1");

    tokio::time::timeout(Duration::from_secs(15), step_a_done.notified())
        .await
        .expect("step_a never ran within 15s");

    // The handler signals before its result is recorded, and aborting the
    // worker cancels its handlers, so wait for the settlement itself. The
    // workflow then sleeps before step_b, which leaves room for the abort.
    let step_a_promise = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match promises_a.get(&step_a_child_id).await {
                Ok(p) if p.is_settled() => return p,
                _ => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    })
    .await
    .expect("step_a child promise not settled within 5s");

    // The workflow is now sleeping between step_a and step_b. Abort worker A
    // with no graceful shutdown to simulate a hard process kill (SIGKILL).
    worker_a_task.abort();
    let _ = worker_a_task.await; // ignore JoinError (expected: cancelled)

    // ── Verify partial state ───────────────────────────────────────────────────

    assert!(
        step_a_promise.is_settled(),
        "step_a child promise ({step_a_child_id}) must be settled after crash; state={}",
        step_a_promise.state
    );

    // step_b's child promise must not be settled (may not exist yet).
    match promises_a.get(&step_b_child_id).await {
        Err(_) => {
            // 404: child does not exist yet - correct.
        }
        Ok(p) => {
            assert!(
                !p.is_settled(),
                "step_b child promise ({step_b_child_id}) must NOT be settled just after crash; state={}",
                p.state
            );
        }
    }

    // step_a must have run exactly once.
    assert_eq!(
        step_a_count.load(Ordering::SeqCst),
        1,
        "step_a must have run exactly once before the crash"
    );
    // step_b must not have run at all yet.
    assert_eq!(
        step_b_count.load(Ordering::SeqCst),
        0,
        "step_b must not have run before the crash"
    );

    // ── Worker B: fresh worker that resumes the workflow ───────────────────────
    //
    // The server will re-deliver an execute message for the workflow task once
    // the lease TTL (TTL_MS) expires and the task transitions back to "pending".

    let config_b = ClientConfig::new(&nats_url, &http_url)
        .group("crash-test")
        .pid("worker-b")
        .ttl(TTL_MS);

    let mut r_b = Client::connect(config_b)
        .await
        .expect("worker B connect failed");

    let count_a2 = step_a_count.clone();
    r_b.register("step-a", move |_ctx, _args| {
        let count = count_a2.clone();
        async move {
            // This counter increment proves re-execution if count becomes 2.
            count.fetch_add(1, Ordering::SeqCst);
            Ok(codec::encode(&"step-a-done").unwrap())
        }
    });

    let count_b2 = step_b_count.clone();
    r_b.register("step-b", move |_ctx, _args| {
        let count = count_b2.clone();
        async move {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(codec::encode(&"step-b-done").unwrap())
        }
    });

    r_b.register("workflow", |ctx, _args| async move {
        let a = ctx.step("step-a", vec![]).await?;
        let b = ctx.step("step-b", vec![]).await?;
        let a_str: String = codec::decode(&a).unwrap().unwrap_or_default();
        let b_str: String = codec::decode(&b).unwrap().unwrap_or_default();
        Ok(codec::encode(&format!("{a_str}+{b_str}")).unwrap())
    });

    let worker_b_task = tokio::spawn(async move { r_b.start().await });

    // Wait for the root promise to settle (up to 30s: covers TTL expiry + re-delivery + replay).
    let result = tokio::time::timeout(Duration::from_secs(30), handle.await_result())
        .await
        .expect("workflow did not complete within 30s after worker B started")
        .expect("workflow returned an error");

    // ── Final assertions ───────────────────────────────────────────────────────

    let value: String = codec::decode(&result).unwrap().unwrap();
    assert_eq!(value, "step-a-done+step-b-done", "workflow result mismatch");

    // step_a must still be exactly 1 - not re-executed during worker B's replay.
    assert_eq!(
        step_a_count.load(Ordering::SeqCst),
        1,
        "step_a must have run exactly once total (no re-execution during replay)"
    );

    // step_b must be exactly 1 - executed exactly once by worker B.
    assert_eq!(
        step_b_count.load(Ordering::SeqCst),
        1,
        "step_b must have run exactly once (by worker B)"
    );

    worker_b_task.abort();
    live.close().await.expect("live harness cleanup");
}
