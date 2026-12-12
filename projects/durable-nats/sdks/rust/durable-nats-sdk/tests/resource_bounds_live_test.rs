//! Live resource retention measurement for the Rust SDK.
//!
//! The workload is a parent that runs a locally registered child. The child
//! suspends the root on a durable timer, the engine resumes it, and the root
//! settles. The counts after N and 2N cycles must equal the warm-up baseline.

use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use durable_nats_sdk::__test_resource_counters::{self, ProcessResourceCounts};
use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::codec;
use durable_nats_sdk::connect_network::ConnectNetwork;
use durable_nats_sdk::engine::ENGINE_INFO_CAPABILITY;
use durable_nats_sdk::error::Result;
use durable_nats_sdk::events::WorkerOperationalEvent;
use durable_nats_sdk::network::{Network, NetworkConnectionState};
use durable_nats_sdk::worker::{WorkerReadiness, WorkerResourceCounts};
use futures::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Notify;

mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

const CYCLES_N: usize = 4;
const CYCLES_2N: usize = 8;
const RUNTIME_TASK_TOLERANCE: i64 = 4;

struct DropGauge(Arc<AtomicUsize>);

impl Drop for DropGauge {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn counted_stream<S>(
    stream: S,
    counter: Arc<AtomicUsize>,
) -> Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>
where
    S: Stream<Item = Vec<u8>> + Send + 'static,
{
    counter.fetch_add(1, Ordering::SeqCst);
    let guard = DropGauge(counter);
    Box::pin(stream.map(move |item| {
        let _ = &guard;
        item
    }))
}

struct CountingNetwork {
    inner: ConnectNetwork,
    active_subscriptions: Arc<AtomicUsize>,
}

impl CountingNetwork {
    fn new(nats_url: &str, group: &str, http_url: String) -> Self {
        Self {
            inner: ConnectNetwork::new(nats_url, group, http_url),
            active_subscriptions: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn active_subscriptions(&self) -> usize {
        self.active_subscriptions.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Network for CountingNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        self.inner.send(request_json).await
    }

    async fn subscribe(
        &self,
        subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        let stream = self.inner.subscribe(subject).await?;
        Ok(counted_stream(stream, self.active_subscriptions.clone()))
    }

    fn new_inbox(&self) -> String {
        self.inner.new_inbox()
    }

    fn connection_state(&self) -> NetworkConnectionState {
        self.inner.connection_state()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct LiveSnapshot {
    active_subscriptions: usize,
    network_arc_strong: usize,
    worker: WorkerResourceCounts,
    process: ProcessResourceCounts,
    runtime_tasks: usize,
}

fn snapshot(network: &Arc<CountingNetwork>, client: &Client) -> LiveSnapshot {
    LiveSnapshot {
        active_subscriptions: network.active_subscriptions(),
        network_arc_strong: Arc::strong_count(network),
        worker: client.__resource_counts_for_test(),
        process: __test_resource_counters::snapshot(),
        runtime_tasks: tokio::runtime::Handle::current()
            .metrics()
            .num_alive_tasks(),
    }
}

fn assert_same_resources(actual: &LiveSnapshot, expected: &LiveSnapshot) {
    assert_eq!(actual.active_subscriptions, expected.active_subscriptions);
    assert_eq!(actual.network_arc_strong, expected.network_arc_strong);
    assert_eq!(actual.worker, expected.worker);
    assert_eq!(actual.process, expected.process);
    let difference = actual.runtime_tasks as i64 - expected.runtime_tasks as i64;
    assert!(
        difference.abs() <= RUNTIME_TASK_TOLERANCE,
        "runtime task count moved from {} to {}",
        expected.runtime_tasks,
        actual.runtime_tasks
    );
}

fn measure(label: &str, snapshot: &LiveSnapshot) {
    eprintln!(
        "RESOURCE_LIVE_MEASURE {label} {}",
        serde_json::to_string(snapshot).unwrap()
    );
}

async fn wait_for_engine(nats_url: &str, http_url: &str) {
    let probe = Client::connect(
        ClientConfig::new(nats_url, http_url)
            .group("resource-bounds-live-probe")
            .pid("probe"),
    )
    .await
    .expect("probe client");
    tokio::time::timeout(Duration::from_secs(60), async {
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

async fn wait_for_readiness(client: &Client, expected: WorkerReadiness) {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            if client.readiness() == expected {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("readiness did not become {expected:?}"));
}

async fn run_cycle(client: &Client, id: &str) {
    let handle = client
        .workflows()
        .start(id, "workflow", &json!({}))
        .await
        .expect("start workflow");
    let result = tokio::time::timeout(Duration::from_secs(30), handle.await_result())
        .await
        .expect("workflow did not finish")
        .expect("await_result");
    let decoded: Option<String> = codec::decode(&result).expect("decode");
    assert_eq!(decoded.as_deref(), Some("done"));
}

async fn wait_for_quiescence(network: &Arc<CountingNetwork>, client: &Client) {
    for _ in 0..1_000 {
        let snapshot = snapshot(network, client);
        if snapshot.worker.active_attempts == 0
            && snapshot.process.handler_tasks == 0
            && snapshot.process.delivery_dedupe_entries == 0
            && snapshot.process.active_timeouts == 0
            && snapshot.process.heartbeat_loops == 0
            && snapshot.process.active_intervals == 0
            && snapshot.active_subscriptions == 1
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let snapshot = snapshot(network, client);
    panic!("worker did not reach quiescence: {snapshot:?}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn live_suspend_resume_returns_sdk_resources_to_start() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();
    wait_for_engine(&nats_url, &http_url).await;

    let suffix = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let group = format!("resource-bounds-live-{suffix}");
    let network = Arc::new(CountingNetwork::new(&nats_url, &group, http_url));
    let mut client = Client::with_network(
        ClientConfig::new(&nats_url, "http://unused")
            .group(&group)
            .pid("resource-bounds-live-worker")
            .ttl(3_600_000)
            .required_capabilities([ENGINE_INFO_CAPABILITY]),
        network.clone(),
    )
    .with_operational_events(|_: &WorkerOperationalEvent| {});
    client.register("child", |ctx, _args| async move {
        ctx.sleep(Duration::from_millis(20)).await?;
        Ok(durable_nats_sdk::wire::Value::default())
    });
    client.register("workflow", |ctx, _args| async move {
        ctx.step("child", vec![]).await?;
        Ok(codec::encode(&"done").unwrap())
    });
    let client = Arc::new(client);

    let shutdown = Arc::new(Notify::new());
    let worker = {
        let client = client.clone();
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            client
                .start_until(async move { shutdown.notified().await })
                .await
                .expect("worker stopped");
        })
    };
    wait_for_readiness(&client, WorkerReadiness::Healthy).await;

    run_cycle(&client, &format!("{group}-warmup-0")).await;
    wait_for_quiescence(&network, &client).await;
    run_cycle(&client, &format!("{group}-warmup-1")).await;
    wait_for_quiescence(&network, &client).await;
    let baseline = snapshot(&network, &client);
    measure("start", &baseline);

    for index in 0..CYCLES_N {
        run_cycle(&client, &format!("{group}-n-{index}")).await;
    }
    wait_for_quiescence(&network, &client).await;
    let after_n = snapshot(&network, &client);
    measure("after_n", &after_n);
    assert_same_resources(&after_n, &baseline);

    for index in 0..(CYCLES_2N - CYCLES_N) {
        run_cycle(&client, &format!("{group}-2n-{index}")).await;
    }
    wait_for_quiescence(&network, &client).await;
    let after_2n = snapshot(&network, &client);
    measure("after_2n", &after_2n);
    assert_same_resources(&after_2n, &baseline);

    shutdown.notify_one();
    tokio::time::timeout(Duration::from_secs(30), worker)
        .await
        .expect("worker did not stop")
        .expect("worker task");
    let stopped = snapshot(&network, &client);
    measure("stopped", &stopped);
    assert!(!stopped.worker.probe_stop_registered);
    assert!(!stopped.worker.delivery_probe_registered);
    assert_eq!(stopped.active_subscriptions, 0);
    assert_eq!(stopped.process.timer_loops, 0);
    assert_eq!(stopped.process.active_sleeps, 0);
    assert_eq!(stopped.process.active_intervals, 0);
    assert_eq!(stopped.process.active_timeouts, 0);
    assert_eq!(stopped.process.heartbeat_loops, 0);
    assert_eq!(stopped.process.heartbeat_tasks, 0);
    assert_eq!(stopped.process.handler_tasks, 0);
    assert_eq!(stopped.process.delivery_dedupe_entries, 0);

    drop(client);
    assert_eq!(Arc::strong_count(&network), 1);
    drop(network);
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if tokio::runtime::Handle::current()
                .metrics()
                .num_alive_tasks()
                == 0
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("SDK tasks did not exit after client close");
    let process = __test_resource_counters::snapshot();
    assert_eq!(process.timer_loops, 0);
    assert_eq!(process.dispatcher_threads, 0);
    assert_eq!(process.heartbeat_loops, 0);
    assert_eq!(process.handler_tasks, 0);

    live.close().await.expect("live harness cleanup");
}
