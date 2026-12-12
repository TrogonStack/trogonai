//! Live execution-limit coverage for a worker that finishes after a
//! replacement has already settled the task.

use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::codec;
use durable_nats_sdk::connect_network::ConnectNetwork;
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::error::Result;
use durable_nats_sdk::network::{Network, Transport};
use durable_nats_sdk::promises::CreateOptions;
use durable_nats_sdk::worker::{Registry, Worker, WorkerConfig};
use futures::Stream;
use serde_json::Value as Json;
use tokio::sync::Notify;

mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

const ROOT_ID: &str = "limited-root";
const TTL_MS: i64 = 1_000;
const LIMIT_MS: i64 = 3_000;

#[derive(Debug)]
struct HeartbeatSeen {
    at: Instant,
    task_ids: Vec<String>,
}

#[derive(Default)]
struct Observation {
    heartbeats: Mutex<Vec<HeartbeatSeen>>,
    fulfill_statuses: Mutex<Vec<i32>>,
    refused_at: Mutex<Option<Instant>>,
}

struct ObservingNetwork {
    inner: Arc<dyn Network>,
    observation: Arc<Observation>,
}

#[async_trait]
impl Network for ObservingNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        let request: Json = serde_json::from_str(&request_json)?;
        let kind = request["kind"].as_str().unwrap_or("").to_owned();
        if kind == "task.heartbeat" {
            let task_ids = request["data"]["tasks"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|task| task["id"].as_str().map(str::to_owned))
                .collect();
            self.observation
                .heartbeats
                .lock()
                .unwrap()
                .push(HeartbeatSeen {
                    at: Instant::now(),
                    task_ids,
                });
        }

        let response = self.inner.send(request_json).await?;
        if kind == "task.fulfill" {
            let reply: Json = serde_json::from_str(&response)?;
            let status = reply["head"]["status"].as_i64().unwrap_or(0) as i32;
            self.observation
                .fulfill_statuses
                .lock()
                .unwrap()
                .push(status);
            if status == 409 {
                let mut refused_at = self.observation.refused_at.lock().unwrap();
                if refused_at.is_none() {
                    *refused_at = Some(Instant::now());
                }
            }
        }
        Ok(response)
    }

    async fn subscribe(
        &self,
        subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        self.inner.subscribe(subject).await
    }

    fn new_inbox(&self) -> String {
        self.inner.new_inbox()
    }
}

async fn wait_for_engine(nats_url: &str, http_url: &str) {
    let probe = Client::connect(
        ClientConfig::new(nats_url, http_url)
            .group("lost-ownership-probe")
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

fn register_workflow(registry: &mut Registry) {
    registry.register("workflow", |ctx, _args| async move {
        ctx.step("side-effect", Vec::new()).await
    });
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires NATS and a pre-built durable-nats binary"]
async fn late_settlement_is_refused_and_replacement_result_wins() -> anyhow::Result<()> {
    let mut options = HarnessOptions::from_env();
    options.extra_args = vec!["--task-execution-limit".to_owned(), LIMIT_MS.to_string()];
    let Some(live) = LiveHarness::start_or_skip(options).await else {
        return Ok(());
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();
    wait_for_engine(&nats_url, &http_url).await;

    let suffix = format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let group = format!("lost-ownership-{suffix}");
    let target = format!("nats://workers.{group}");

    let observation = Arc::new(Observation::default());
    let inner: Arc<dyn Network> = Arc::new(ConnectNetwork::with_timeout(
        &nats_url,
        group.clone(),
        &http_url,
        Duration::from_secs(30),
    ));
    let network = Arc::new(ObservingNetwork {
        inner,
        observation: observation.clone(),
    });
    let transport = Arc::new(Transport::new(network, group.clone()));

    let entered_a = Arc::new(Notify::new());
    let calls_a = Arc::new(AtomicUsize::new(0));
    let mut registry_a = Registry::new();
    register_workflow(&mut registry_a);
    {
        let entered_a = entered_a.clone();
        let calls_a = calls_a.clone();
        registry_a.register("side-effect", move |_ctx, _args| {
            let entered_a = entered_a.clone();
            let calls_a = calls_a.clone();
            async move {
                calls_a.fetch_add(1, Ordering::SeqCst);
                entered_a.notify_one();
                tokio::time::sleep(Duration::from_millis(7_000)).await;
                codec::encode(&"worker-a")
            }
        });
    }
    let worker_a = Worker::new(
        WorkerConfig {
            nats_url: nats_url.clone(),
            group: group.clone(),
            pid: "worker-a".to_owned(),
            ttl: TTL_MS,
            ..WorkerConfig::default()
        },
        registry_a,
        transport,
        Arc::new(DependencyMap::new()),
    )
    .with_max_concurrency(1)?;
    let shutdown_a = Arc::new(Notify::new());
    let worker_a_shutdown = shutdown_a.clone();
    let worker_a_task = tokio::spawn(async move {
        worker_a
            .start_until(async move { worker_a_shutdown.notified().await })
            .await
    });
    tokio::time::sleep(Duration::from_millis(300)).await;

    let control = Client::connect(
        ClientConfig::new(&nats_url, &http_url)
            .group(group.clone())
            .pid("control"),
    )
    .await?;
    let (_, handle) = control
        .promises()
        .create(
            CreateOptions::new(ROOT_ID, i64::MAX)
                .tag("workflow:target", target)
                .tag("workflow:fn", "workflow"),
        )
        .await?;

    tokio::time::timeout(Duration::from_secs(10), entered_a.notified())
        .await
        .expect("worker A did not enter the slow step");

    let calls_b = Arc::new(AtomicUsize::new(0));
    let mut worker_b = Client::connect(
        ClientConfig::new(&nats_url, &http_url)
            .group(group.clone())
            .pid("worker-b")
            .ttl(TTL_MS),
    )
    .await?;
    register_workflow_for_client(&mut worker_b, calls_b.clone());
    let shutdown_b = Arc::new(Notify::new());
    let worker_b_shutdown = shutdown_b.clone();
    let worker_b_task = tokio::spawn(async move {
        worker_b
            .start_until(async move { worker_b_shutdown.notified().await })
            .await
    });

    let result = tokio::time::timeout(Duration::from_secs(25), handle.await_result())
        .await
        .expect("workflow did not finish")?;
    let result: String = codec::decode(&result)?.expect("workflow value");
    assert_eq!(result, "worker-b");
    assert_eq!(calls_b.load(Ordering::SeqCst), 1);

    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if observation.refused_at.lock().unwrap().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("worker A's late settlement was not refused");
    assert!(
        observation.fulfill_statuses.lock().unwrap().contains(&409),
        "worker A did not receive a 409 for its late settlement"
    );

    let refused_at = observation.refused_at.lock().unwrap().unwrap();
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let heartbeats_after_refusal: Vec<Vec<String>> = observation
        .heartbeats
        .lock()
        .unwrap()
        .iter()
        .filter(|heartbeat| heartbeat.at > refused_at)
        .map(|heartbeat| heartbeat.task_ids.clone())
        .collect();
    assert!(
        !heartbeats_after_refusal
            .iter()
            .any(|ids| ids.iter().any(|id| id == ROOT_ID)),
        "worker A kept heartbeating the refused task: {heartbeats_after_refusal:?}"
    );

    let child = control.promises().get(&format!("{ROOT_ID}/0")).await?;
    let child_result: String = codec::decode(&child.value)?.expect("child value");
    assert_eq!(child.state, "resolved");
    assert_eq!(child_result, "worker-b");
    assert_eq!(calls_a.load(Ordering::SeqCst), 1);

    shutdown_a.notify_one();
    shutdown_b.notify_one();
    let _ = tokio::time::timeout(Duration::from_secs(5), worker_a_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), worker_b_task).await;
    live.close().await?;
    Ok(())
}

fn register_workflow_for_client(client: &mut Client, calls: Arc<AtomicUsize>) {
    client.register("workflow", |ctx, _args| async move {
        ctx.step("side-effect", Vec::new()).await
    });
    client.register("side-effect", move |_ctx, _args| {
        let calls = calls.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            codec::encode(&"worker-b")
        }
    });
}
