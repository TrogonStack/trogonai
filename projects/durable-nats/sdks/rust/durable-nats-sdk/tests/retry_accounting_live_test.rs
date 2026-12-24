//! Live acceptance for run-wide retry accounting across worker replacement.
//!
//! Run with:
//!   DURABLE_NATS_LIVE_REQUIRED=1 DURABLE_NATS_E2E_BINARY=/path/to/durable-nats \
//!     cargo test --test retry_accounting_live_test -- --ignored

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::connect_network::ConnectNetwork;
use durable_nats_sdk::error::ClientError;
use durable_nats_sdk::network::Transport;
use durable_nats_sdk::promises::CreateOptions;
use durable_nats_sdk::retry::{RetryAttemptScope, RetryPolicy};
use durable_nats_sdk::wire::Value;
use serde_json::{json, Value as Json};
use tokio::sync::Notify;

mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

fn retry_policy() -> RetryPolicy {
    RetryPolicy {
        max_attempts: 3,
        base_delay_ms: 1_000,
        max_delay_ms: 1_000,
        multiplier: 1.0,
        policy_id: None,
    }
}

fn suffix() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

async fn wait_for_engine(nats_url: &str, http_url: &str) {
    let probe = Client::connect(
        ClientConfig::new(nats_url, http_url)
            .group("retry-accounting-probe")
            .pid("probe"),
    )
    .await
    .expect("probe client");
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if probe.engine_info().await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("engine did not become ready");
}

async fn task_record(transport: &Arc<Transport>, id: &str) -> Json {
    transport
        .send("task.get", json!({ "id": id }))
        .await
        .expect("task.get")
        .data["task"]
        .clone()
}

async fn wait_for_task<F>(transport: &Arc<Transport>, id: &str, mut predicate: F) -> Json
where
    F: FnMut(&Json) -> bool,
{
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let task = task_record(transport, id).await;
            if predicate(&task) {
                return task;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("task did not reach the expected retry envelope")
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires NATS and a pre-built durable-nats binary"]
async fn replacement_worker_continues_the_count_and_exhausts_exactly_once() -> anyhow::Result<()> {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return Ok(());
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();
    wait_for_engine(&nats_url, &http_url).await;

    let suffix = suffix();
    let group = format!("retry-replacement-{suffix}");
    let target = format!("nats://workers.{group}");
    let task_id = format!("retry-replacement-task-{suffix}");
    let control = Client::connect(
        ClientConfig::new(&nats_url, &http_url)
            .group(group.clone())
            .pid("control"),
    )
    .await?;
    let control_transport = Arc::new(Transport::new(
        Arc::new(ConnectNetwork::new(&nats_url, group.clone(), &http_url)),
        group.clone(),
    ));

    let entered_a = Arc::new(Notify::new());
    let release_a = Arc::new(Notify::new());
    let calls_a = Arc::new(AtomicUsize::new(0));
    let mut client_a = Client::connect(
        ClientConfig::new(&nats_url, &http_url)
            .group(group.clone())
            .pid("worker-a")
            .ttl(1_000),
    )
    .await?;
    {
        let entered = entered_a.clone();
        let release = release_a.clone();
        let calls = calls_a.clone();
        client_a.register_with_policy(
            "flaky",
            move |_ctx, _args| {
                let entered = entered.clone();
                let release = release.clone();
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    entered.notify_one();
                    release.notified().await;
                    Err(ClientError::Rejected("first failure".to_owned()))
                }
            },
            retry_policy(),
        );
    }
    let client_a = Arc::new(client_a);
    let shutdown_a = Arc::new(Notify::new());
    let worker_a = {
        let client = client_a.clone();
        let shutdown = shutdown_a.clone();
        tokio::spawn(async move {
            client
                .start_until(async move { shutdown.notified().await })
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(500)).await;

    let (_, handle) = control
        .promises()
        .create(
            CreateOptions::new(task_id.clone(), i64::MAX)
                .tag("workflow:target", target)
                .tag("workflow:fn", "flaky"),
        )
        .await?;

    tokio::time::timeout(Duration::from_secs(15), entered_a.notified())
        .await
        .expect("worker A did not execute");
    shutdown_a.notify_one();
    tokio::time::sleep(Duration::from_millis(100)).await;
    release_a.notify_one();
    tokio::time::timeout(Duration::from_secs(10), worker_a)
        .await
        .expect("worker A did not stop")??;

    let retained = wait_for_task(&control_transport, &task_id, |task| {
        task["attemptCount"] == 1 && task["state"] == "pending"
    })
    .await;
    assert_eq!(retained["failureClass"], "business");

    let seen_b = Arc::new(Mutex::new(Vec::new()));
    let calls_b = Arc::new(AtomicUsize::new(0));
    let mut client_b = Client::connect(
        ClientConfig::new(&nats_url, &http_url)
            .group(group.clone())
            .pid("worker-b")
            .ttl(1_000),
    )
    .await?;
    {
        let seen = seen_b.clone();
        let calls = calls_b.clone();
        client_b.register_with_policy(
            "flaky",
            move |ctx, _args| {
                let seen = seen.clone();
                let calls = calls.clone();
                async move {
                    seen.lock()
                        .unwrap()
                        .push((ctx.retry_attempt(), ctx.retry_attempt_scope()));
                    calls.fetch_add(1, Ordering::SeqCst);
                    Err(ClientError::Rejected("still failing".to_owned()))
                }
            },
            retry_policy(),
        );
    }
    let client_b = Arc::new(client_b);
    let shutdown_b = Arc::new(Notify::new());
    let worker_b = {
        let client = client_b.clone();
        let shutdown = shutdown_b.clone();
        tokio::spawn(async move {
            client
                .start_until(async move { shutdown.notified().await })
                .await
        })
    };

    let result = tokio::time::timeout(Duration::from_secs(30), handle.await_result()).await;
    assert!(result.is_ok(), "run did not settle");
    assert!(result.unwrap().is_err(), "run should reject at exhaustion");
    assert_eq!(calls_a.load(Ordering::SeqCst), 1);
    assert_eq!(calls_b.load(Ordering::SeqCst), 2);
    assert_eq!(
        *seen_b.lock().unwrap(),
        vec![
            (1, RetryAttemptScope::RunWide),
            (2, RetryAttemptScope::RunWide)
        ]
    );
    assert_eq!(client_b.retry_accounting_mode(), RetryAttemptScope::RunWide);

    shutdown_b.notify_one();
    tokio::time::timeout(Duration::from_secs(10), worker_b)
        .await
        .expect("worker B did not stop")??;
    live.close().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires NATS and a pre-built durable-nats binary"]
async fn lease_loss_does_not_consume_the_retry_budget() -> anyhow::Result<()> {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return Ok(());
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();
    wait_for_engine(&nats_url, &http_url).await;

    let suffix = suffix();
    let group = format!("retry-lease-{suffix}");
    let target = format!("nats://workers.{group}");
    let task_id = format!("retry-lease-task-{suffix}");
    let control = Client::connect(
        ClientConfig::new(&nats_url, &http_url)
            .group(group.clone())
            .pid("control"),
    )
    .await?;
    let control_transport = Arc::new(Transport::new(
        Arc::new(ConnectNetwork::new(&nats_url, group.clone(), &http_url)),
        group.clone(),
    ));

    let entered_a = Arc::new(Notify::new());
    let release_a = Arc::new(Notify::new());
    let mut client_a = Client::connect(
        ClientConfig::new(&nats_url, &http_url)
            .group(group.clone())
            .pid("worker-a")
            .ttl(500),
    )
    .await?;
    {
        let entered = entered_a.clone();
        let release = release_a.clone();
        client_a.register_with_policy(
            "flaky",
            move |_ctx, _args| {
                let entered = entered.clone();
                let release = release.clone();
                async move {
                    entered.notify_one();
                    release.notified().await;
                    Err(ClientError::Rejected("charge once".to_owned()))
                }
            },
            retry_policy(),
        );
    }
    let client_a = Arc::new(client_a);
    let shutdown_a = Arc::new(Notify::new());
    let worker_a = {
        let client = client_a.clone();
        let shutdown = shutdown_a.clone();
        tokio::spawn(async move {
            client
                .start_until(async move { shutdown.notified().await })
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(500)).await;

    let (_, handle) = control
        .promises()
        .create(
            CreateOptions::new(task_id.clone(), i64::MAX)
                .tag("workflow:target", target)
                .tag("workflow:fn", "flaky"),
        )
        .await?;
    tokio::time::timeout(Duration::from_secs(15), entered_a.notified())
        .await
        .expect("worker A did not execute");
    shutdown_a.notify_one();
    tokio::time::sleep(Duration::from_millis(100)).await;
    release_a.notify_one();
    tokio::time::timeout(Duration::from_secs(10), worker_a)
        .await
        .expect("worker A did not stop")??;
    wait_for_task(&control_transport, &task_id, |task| {
        task["attemptCount"] == 1 && task["state"] == "pending"
    })
    .await;

    let entered_b = Arc::new(Notify::new());
    let mut client_b = Client::connect(
        ClientConfig::new(&nats_url, &http_url)
            .group(group.clone())
            .pid("worker-b")
            .ttl(500),
    )
    .await?;
    {
        let entered = entered_b.clone();
        client_b.register_with_policy(
            "flaky",
            move |_ctx, _args| {
                let entered = entered.clone();
                async move {
                    entered.notify_one();
                    std::future::pending::<()>().await;
                    Ok(Value::default())
                }
            },
            retry_policy(),
        );
    }
    let worker_b = tokio::spawn(async move { client_b.start().await });
    tokio::time::timeout(Duration::from_secs(15), entered_b.notified())
        .await
        .expect("worker B did not take the lease");
    worker_b.abort();
    let _ = worker_b.await;

    let seen_c = Arc::new(Mutex::new(Vec::new()));
    let mut client_c = Client::connect(
        ClientConfig::new(&nats_url, &http_url)
            .group(group.clone())
            .pid("worker-c")
            .ttl(500),
    )
    .await?;
    {
        let seen = seen_c.clone();
        client_c.register_with_policy(
            "flaky",
            move |ctx, _args| {
                let seen = seen.clone();
                async move {
                    seen.lock()
                        .unwrap()
                        .push((ctx.retry_attempt(), ctx.retry_attempt_scope()));
                    Ok(Value::default())
                }
            },
            retry_policy(),
        );
    }
    let client_c = Arc::new(client_c);
    let shutdown_c = Arc::new(Notify::new());
    let worker_c = {
        let client = client_c.clone();
        let shutdown = shutdown_c.clone();
        tokio::spawn(async move {
            client
                .start_until(async move { shutdown.notified().await })
                .await
        })
    };

    let result = tokio::time::timeout(Duration::from_secs(30), handle.await_result()).await;
    assert!(result.is_ok(), "run did not settle after lease loss");
    assert!(result.unwrap().is_ok(), "replacement should succeed");
    assert_eq!(
        *seen_c.lock().unwrap(),
        vec![(1, RetryAttemptScope::RunWide)]
    );
    assert_eq!(client_c.retry_accounting_mode(), RetryAttemptScope::RunWide);
    let final_task = task_record(&control_transport, &task_id).await;
    assert_eq!(final_task["attemptCount"], 1);

    shutdown_c.notify_one();
    tokio::time::timeout(Duration::from_secs(10), worker_c)
        .await
        .expect("worker C did not stop")??;
    live.close().await?;
    Ok(())
}
