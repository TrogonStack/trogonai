use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::codec;
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::local_network::LocalNetwork;
use durable_nats_sdk::network::{worker_subject, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::worker::{Registry, Worker, WorkerConfig};
use serde_json::json;
use tokio::sync::Notify;

mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

async fn takeover_wait_for_engine_info(http_url: &str) {
    let client = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        if tokio::time::Instant::now() >= deadline {
            panic!("engine discovery did not become ready within 30s");
        }
        let response = client
            .post(format!("{http_url}/durable_nats.v1.EngineService/Info"))
            .json(&json!({"origin": "takeover-test"}))
            .timeout(Duration::from_secs(1))
            .send()
            .await;
        if response.is_ok_and(|response| response.status().is_success()) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn start_until_joins_an_active_handler_before_returning() -> anyhow::Result<()> {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env().broker_only()).await
    else {
        return Ok(());
    };
    let nats_url = live.nats_url().to_owned();

    let network = Arc::new(LocalNetwork::new());
    let transport = Arc::new(Transport::new(network.clone(), "drain-test"));
    PromiseClient::new(transport.clone())
        .create(
            CreateOptions::new("drain-task", i64::MAX)
                .tag("workflow:target", "nats://workers.drain-test")
                .tag("workflow:fn", "slow"),
        )
        .await?;

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mut registry = Registry::new();
    {
        let entered = entered.clone();
        let release = release.clone();
        registry.register("slow", move |_ctx, _args| {
            let entered = entered.clone();
            let release = release.clone();
            async move {
                entered.notify_one();
                release.notified().await;
                codec::encode(&"done")
            }
        });
    }

    let worker = Worker::new(
        WorkerConfig {
            nats_url: nats_url.clone(),
            group: "drain-test".to_owned(),
            pid: "drain-worker".to_owned(),
            ttl: 30_000,
            ..WorkerConfig::default()
        },
        registry,
        transport.clone(),
        Arc::new(DependencyMap::new()),
    );
    let shutdown = Arc::new(Notify::new());
    let worker_shutdown = shutdown.clone();
    let mut worker_task = tokio::spawn(async move {
        worker
            .start_until(async move { worker_shutdown.notified().await })
            .await
    });

    let nc = async_nats::connect(&nats_url).await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    nc.publish(
        worker_subject("drain-test"),
        json!({"kind":"execute","data":{"task":{"id":"drain-task","version":0}}})
            .to_string()
            .into(),
    )
    .await?;
    entered.notified().await;

    shutdown.notify_one();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut worker_task)
            .await
            .is_err(),
        "shutdown must wait for the active handler"
    );
    release.notify_one();
    worker_task.await??;

    let promise = PromiseClient::new(transport).get("drain-task").await?;
    assert_eq!(promise.state, "resolved");
    live.close().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn start_until_with_deadline_reports_unknown_active_handlers() -> anyhow::Result<()> {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env().broker_only()).await
    else {
        return Ok(());
    };
    let nats_url = live.nats_url().to_owned();
    let network = Arc::new(LocalNetwork::new());
    let transport = Arc::new(Transport::new(network.clone(), "deadline-test"));
    PromiseClient::new(transport.clone())
        .create(
            CreateOptions::new("deadline-task", i64::MAX)
                .tag("workflow:target", "nats://workers.deadline-test")
                .tag("workflow:fn", "slow"),
        )
        .await?;
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mut registry = Registry::new();
    {
        let entered = entered.clone();
        let release = release.clone();
        registry.register("slow", move |_ctx, _args| {
            let entered = entered.clone();
            let release = release.clone();
            async move {
                entered.notify_one();
                release.notified().await;
                codec::encode(&"done")
            }
        });
    }
    let worker = Worker::new(
        WorkerConfig {
            nats_url: nats_url.clone(),
            group: "deadline-test".to_owned(),
            pid: "deadline-worker".to_owned(),
            ttl: 30_000,
            ..WorkerConfig::default()
        },
        registry,
        transport.clone(),
        Arc::new(DependencyMap::new()),
    );
    let shutdown = Arc::new(Notify::new());
    let worker_shutdown = shutdown.clone();
    let worker_task = tokio::spawn(async move {
        worker
            .start_until_with_deadline(
                async move { worker_shutdown.notified().await },
                Some(Duration::from_millis(5)),
            )
            .await
    });
    let nc = async_nats::connect(&nats_url).await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    nc.publish(
        worker_subject("deadline-test"),
        json!({"kind":"execute","data":{"task":{"id":"deadline-task","version":0}}})
            .to_string()
            .into(),
    )
    .await?;
    entered.notified().await;
    shutdown.notify_one();
    assert_eq!(
        worker_task.await??,
        durable_nats_sdk::worker::WorkerStopResult::Deadline { active_handlers: 1 }
    );
    let promise = PromiseClient::new(transport.clone())
        .get("deadline-task")
        .await?;
    assert_eq!(promise.state, "pending");
    release.notify_one();
    live.close().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn max_concurrency_keeps_active_handlers_bounded() -> anyhow::Result<()> {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env().broker_only()).await
    else {
        return Ok(());
    };
    let nats_url = live.nats_url().to_owned();
    let network = Arc::new(LocalNetwork::new());
    let transport = Arc::new(Transport::new(network.clone(), "admission-test"));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let active = Arc::new(AtomicUsize::new(0));
    let maximum = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(AtomicUsize::new(0));

    let mut registry = Registry::new();
    {
        let (entered, release, active, maximum, started) = (
            entered.clone(),
            release.clone(),
            active.clone(),
            maximum.clone(),
            started.clone(),
        );
        registry.register("slow", move |_ctx, _args| {
            let index = started.fetch_add(1, Ordering::SeqCst);
            let entered = entered.clone();
            let release = release.clone();
            let active = active.clone();
            let maximum = maximum.clone();
            async move {
                let running = active.fetch_add(1, Ordering::SeqCst) + 1;
                maximum.fetch_max(running, Ordering::SeqCst);
                entered.notify_one();
                release.notified().await;
                active.fetch_sub(1, Ordering::SeqCst);
                codec::encode(&index)
            }
        });
    }

    let worker = Worker::new(
        WorkerConfig {
            nats_url: nats_url.clone(),
            group: "admission-test".to_owned(),
            pid: "admission-worker".to_owned(),
            ttl: 30_000,
            ..WorkerConfig::default()
        },
        registry,
        transport.clone(),
        Arc::new(DependencyMap::new()),
    )
    .with_max_concurrency(1)?;
    for id in ["admission-1", "admission-2", "admission-3"] {
        PromiseClient::new(transport.clone())
            .create(
                CreateOptions::new(id, i64::MAX)
                    .tag("workflow:target", "nats://workers.admission-test")
                    .tag("workflow:fn", "slow"),
            )
            .await?;
    }

    let shutdown = Arc::new(Notify::new());
    let worker_shutdown = shutdown.clone();
    let worker_task = tokio::spawn(async move {
        worker
            .start_until(async move { worker_shutdown.notified().await })
            .await
    });
    let nc = async_nats::connect(&nats_url).await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    for id in ["admission-1", "admission-2", "admission-3"] {
        nc.publish(
            worker_subject("admission-test"),
            json!({"kind":"execute","data":{"task":{"id":id,"version":0}}})
                .to_string()
                .into(),
        )
        .await?;
    }
    entered.notified().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(started.load(Ordering::SeqCst), 1);
    assert_eq!(maximum.load(Ordering::SeqCst), 1);
    release.notify_one();
    entered.notified().await;
    release.notify_one();
    entered.notified().await;
    release.notify_one();
    shutdown.notify_one();
    worker_task.await??;
    live.close().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker or an existing broker"]
async fn deadline_counts_running_handlers_not_admission_waiters() -> anyhow::Result<()> {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env().broker_only()).await
    else {
        return Ok(());
    };
    let nats_url = live.nats_url().to_owned();
    anyhow::ensure!(
        nats_url.starts_with("nats://127.0.0.1:") || nats_url.starts_with("nats://[::1]:"),
        "Rust admission deadline regression requires a literal-loopback broker"
    );
    let network = Arc::new(LocalNetwork::new());
    let transport = Arc::new(Transport::new(network.clone(), "admission-deadline-test"));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mut registry = Registry::new();
    {
        let entered = entered.clone();
        let release = release.clone();
        registry.register("slow", move |_ctx, _args| {
            let entered = entered.clone();
            let release = release.clone();
            async move {
                entered.notify_one();
                release.notified().await;
                codec::encode(&"done")
            }
        });
    }
    let worker = Worker::new(
        WorkerConfig {
            nats_url: nats_url.clone(),
            group: "admission-deadline-test".to_owned(),
            pid: "admission-deadline-worker".to_owned(),
            ttl: 30_000,
            ..WorkerConfig::default()
        },
        registry,
        transport.clone(),
        Arc::new(DependencyMap::new()),
    )
    .with_max_concurrency(1)?;
    for id in ["admission-deadline-1", "admission-deadline-2"] {
        PromiseClient::new(transport.clone())
            .create(
                CreateOptions::new(id, i64::MAX)
                    .tag("workflow:target", "nats://workers.admission-deadline-test")
                    .tag("workflow:fn", "slow"),
            )
            .await?;
    }
    let shutdown = Arc::new(Notify::new());
    let worker_shutdown = shutdown.clone();
    let worker_task = tokio::spawn(async move {
        worker
            .start_until_with_deadline(
                async move { worker_shutdown.notified().await },
                Some(Duration::from_millis(50)),
            )
            .await
    });
    let nc = async_nats::connect(&nats_url).await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    for id in ["admission-deadline-1", "admission-deadline-2"] {
        nc.publish(
            worker_subject("admission-deadline-test"),
            json!({"kind":"execute","data":{"task":{"id":id,"version":0}}})
                .to_string()
                .into(),
        )
        .await?;
    }
    entered.notified().await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    shutdown.notify_one();
    assert_eq!(
        worker_task.await??,
        durable_nats_sdk::worker::WorkerStopResult::Deadline { active_handlers: 1 }
    );
    release.notify_one();
    live.close().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn abrupt_worker_exit_is_taken_over_by_a_replacement_worker() -> anyhow::Result<()> {
    let mut options = HarnessOptions::from_env();
    options.extra_args = vec!["--retry-ttl".to_owned(), "500".to_owned()];
    let Some(live) = LiveHarness::start_or_skip(options).await else {
        return Ok(());
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();

    takeover_wait_for_engine_info(&http_url).await;

    let group = "takeover-test";
    let mut replacement = Client::connect(
        ClientConfig::new(&nats_url, &http_url)
            .group(group)
            .pid("worker-b")
            .ttl(1_000),
    )
    .await?;
    let handle = replacement
        .workflows()
        .start("takeover-run", "work", &json!({}))
        .await?;

    let entered_path =
        std::env::temp_dir().join(format!("durable-takeover-{}.entered", std::process::id()));
    let _ = std::fs::remove_file(&entered_path);
    let mut first_worker = tokio::process::Command::new(std::env::current_exe()?)
        .arg("--exact")
        .arg("takeover_worker_child_process")
        .arg("--test-threads=1")
        .env("DURABLE_TAKEOVER_NATS_URL", &nats_url)
        .env("DURABLE_TAKEOVER_HTTP_URL", &http_url)
        .env("DURABLE_TAKEOVER_GROUP", group)
        .env("DURABLE_TAKEOVER_ENTERED", &entered_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;

    tokio::time::timeout(Duration::from_secs(30), async {
        while !entered_path.exists() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the first worker did not acquire the task");
    first_worker.kill().await.ok();
    let _ = first_worker.wait().await;
    let _ = std::fs::remove_file(&entered_path);

    replacement.register(
        "work",
        |_ctx, _args| async move { codec::encode(&"second") },
    );
    let replacement_worker = tokio::spawn(async move { replacement.start().await });

    let result = tokio::time::timeout(Duration::from_secs(30), handle.await_result())
        .await
        .expect("replacement worker did not complete the task")?;
    let value: String = codec::decode(&result)?.expect("takeover result value");
    assert_eq!(value, "second");

    replacement_worker.abort();
    let _ = replacement_worker.await;
    live.close().await?;
    Ok(())
}

#[test]
fn takeover_worker_child_process() {
    let (Ok(nats_url), Ok(http_url), Ok(group), Ok(entered_path)) = (
        std::env::var("DURABLE_TAKEOVER_NATS_URL"),
        std::env::var("DURABLE_TAKEOVER_HTTP_URL"),
        std::env::var("DURABLE_TAKEOVER_GROUP"),
        std::env::var("DURABLE_TAKEOVER_ENTERED"),
    ) else {
        return;
    };

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("child runtime");
    runtime.block_on(async move {
        let mut client = Client::connect(
            ClientConfig::new(&nats_url, &http_url)
                .group(group)
                .pid("worker-a")
                .ttl(1_000),
        )
        .await
        .expect("child connect");
        client.register("work", move |_ctx, _args| {
            let entered_path = entered_path.clone();
            async move {
                std::fs::write(&entered_path, b"entered").expect("signal acquired work");
                std::future::pending::<()>().await;
                codec::encode(&"first")
            }
        });
        client.start().await.expect("child worker");
    });
}
