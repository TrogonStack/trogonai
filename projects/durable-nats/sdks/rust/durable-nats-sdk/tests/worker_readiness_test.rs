use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::codec;
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::engine::ENGINE_INFO_CAPABILITY;
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::local_network::LocalNetwork;
use durable_nats_sdk::network::{worker_subject, Network, NetworkConnectionState, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::wire::VERSION;
use durable_nats_sdk::worker::{
    Registry, Worker, WorkerClosedReason, WorkerConfig, WorkerReadiness, WorkerTransport,
};
use futures::Stream;
use serde_json::{json, Value as Json};
use tokio::sync::{mpsc, Notify};
use tokio_stream::wrappers::UnboundedReceiverStream;

const PROBE_ID: &str = "__durable_worker_readiness_probe__";
const STATE_CONNECTED: u8 = 0;
const STATE_DISCONNECTED: u8 = 1;
const STATE_CLOSED: u8 = 2;

#[derive(Clone)]
struct FakeNetwork {
    inner: Arc<LocalNetwork>,
    state: Arc<AtomicU8>,
    delivery_tx: Arc<Mutex<Option<mpsc::UnboundedSender<Vec<u8>>>>>,
    subscribe_calls: Arc<AtomicUsize>,
    subscribe_fails: Arc<AtomicBool>,
    allow_subscribe_when_closed: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<Json>>>,
    request_down: Arc<AtomicBool>,
    probe_status: Arc<Mutex<Option<i32>>>,
    probe_block: Arc<AtomicBool>,
    probe_active: Arc<AtomicUsize>,
    probe_max_active: Arc<AtomicUsize>,
    engine_capabilities: Arc<Mutex<Vec<String>>>,
}

impl FakeNetwork {
    fn new() -> Self {
        Self {
            inner: Arc::new(LocalNetwork::new()),
            state: Arc::new(AtomicU8::new(STATE_CONNECTED)),
            delivery_tx: Arc::new(Mutex::new(None)),
            subscribe_calls: Arc::new(AtomicUsize::new(0)),
            subscribe_fails: Arc::new(AtomicBool::new(false)),
            allow_subscribe_when_closed: Arc::new(AtomicBool::new(false)),
            requests: Arc::new(Mutex::new(Vec::new())),
            request_down: Arc::new(AtomicBool::new(false)),
            probe_status: Arc::new(Mutex::new(None)),
            probe_block: Arc::new(AtomicBool::new(false)),
            probe_active: Arc::new(AtomicUsize::new(0)),
            probe_max_active: Arc::new(AtomicUsize::new(0)),
            engine_capabilities: Arc::new(Mutex::new(vec![ENGINE_INFO_CAPABILITY.to_owned()])),
        }
    }

    fn connection_state(&self) -> NetworkConnectionState {
        match self.state.load(Ordering::SeqCst) {
            STATE_CONNECTED => NetworkConnectionState::Connected,
            STATE_DISCONNECTED => NetworkConnectionState::Disconnected,
            _ => NetworkConnectionState::Closed,
        }
    }

    fn subscribe_calls(&self) -> usize {
        self.subscribe_calls.load(Ordering::SeqCst)
    }

    fn request_count(&self, kind: &str) -> usize {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request["kind"] == kind)
            .count()
    }

    fn probe_count(&self) -> usize {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request["kind"] == "promise.get" && request["data"]["id"] == PROBE_ID)
            .count()
    }

    fn probe_active(&self) -> usize {
        self.probe_active.load(Ordering::SeqCst)
    }

    fn probe_max_active(&self) -> usize {
        self.probe_max_active.load(Ordering::SeqCst)
    }

    fn set_request_down(&self, down: bool) {
        self.request_down.store(down, Ordering::SeqCst);
    }

    fn set_probe_status(&self, status: Option<i32>) {
        *self.probe_status.lock().unwrap() = status;
    }

    fn set_probe_block(&self, block: bool) {
        self.probe_block.store(block, Ordering::SeqCst);
    }

    fn set_subscribe_fails(&self, fails: bool) {
        self.subscribe_fails.store(fails, Ordering::SeqCst);
    }

    fn allow_subscribe_when_closed(&self) {
        self.allow_subscribe_when_closed
            .store(true, Ordering::SeqCst);
    }

    fn set_engine_capabilities(&self, capabilities: Vec<String>) {
        *self.engine_capabilities.lock().unwrap() = capabilities;
    }

    fn drop_delivery(&self) {
        self.state.store(STATE_DISCONNECTED, Ordering::SeqCst);
        self.delivery_tx.lock().unwrap().take();
    }

    fn disconnect_state_only(&self) {
        self.state.store(STATE_DISCONNECTED, Ordering::SeqCst);
    }

    fn drop_subscription(&self) {
        self.delivery_tx.lock().unwrap().take();
    }

    fn restore_delivery(&self) {
        self.state.store(STATE_CONNECTED, Ordering::SeqCst);
    }

    fn close_delivery(&self) {
        self.state.store(STATE_CLOSED, Ordering::SeqCst);
        self.delivery_tx.lock().unwrap().take();
    }

    fn deliver(&self, payload: Vec<u8>) -> bool {
        self.delivery_tx
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|tx| tx.send(payload).is_ok())
    }

    fn delivery_closed(&self) -> bool {
        self.delivery_tx
            .lock()
            .unwrap()
            .as_ref()
            .is_none_or(|tx| tx.is_closed())
    }
}

struct ActiveProbe(Arc<AtomicUsize>);

impl Drop for ActiveProbe {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn response_head(request: &Json, status: i32) -> Json {
    json!({
        "corrId": request["head"]["corrId"].as_str().unwrap_or(""),
        "status": status,
        "version": VERSION,
    })
}

fn engine_info_response(request: &Json, capabilities: &[String]) -> String {
    json!({
        "kind": "engine.info",
        "head": response_head(request, 200),
        "data": {
            "protocolVersion": "1",
            "engineVersion": "test",
            "instanceId": "instance",
            "capabilities": capabilities,
            "scope": "responding_instance",
        },
    })
    .to_string()
}

fn status_response(request: &Json, status: i32) -> String {
    json!({
        "kind": request["kind"].as_str().unwrap_or(""),
        "head": response_head(request, status),
        "data": { "message": "scripted" },
    })
    .to_string()
}

#[async_trait]
impl Network for FakeNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        let request: Json = serde_json::from_str(&request_json)?;
        let kind = request["kind"].as_str().unwrap_or("").to_owned();
        let id = request["data"]["id"].as_str().unwrap_or("").to_owned();
        self.requests.lock().unwrap().push(request.clone());

        if self.request_down.load(Ordering::SeqCst) {
            return Err(ClientError::NetworkError(anyhow::anyhow!(
                "request transport down"
            )));
        }
        if kind == "engine.info" {
            let capabilities = self.engine_capabilities.lock().unwrap().clone();
            return Ok(engine_info_response(&request, &capabilities));
        }
        if kind == "promise.get" && id == PROBE_ID {
            if self.probe_block.load(Ordering::SeqCst) {
                self.probe_active.fetch_add(1, Ordering::SeqCst);
                self.probe_max_active
                    .fetch_max(self.probe_active.load(Ordering::SeqCst), Ordering::SeqCst);
                let _active = ActiveProbe(self.probe_active.clone());
                tokio::time::sleep(Duration::from_secs(60)).await;
                return Err(ClientError::NetworkError(anyhow::anyhow!("probe blocked")));
            }
            if let Some(status) = *self.probe_status.lock().unwrap() {
                return Ok(status_response(&request, status));
            }
        }
        self.inner.send(request_json).await
    }

    async fn subscribe(
        &self,
        _subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        if self.subscribe_fails.load(Ordering::SeqCst)
            || (self.connection_state() == NetworkConnectionState::Closed
                && !self.allow_subscribe_when_closed.load(Ordering::SeqCst))
        {
            return Err(ClientError::NetworkError(anyhow::anyhow!(
                "subscribe failed"
            )));
        }
        self.subscribe_calls.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::unbounded_channel();
        *self.delivery_tx.lock().unwrap() = Some(tx);
        Ok(Box::pin(UnboundedReceiverStream::new(rx)))
    }

    fn new_inbox(&self) -> String {
        self.inner.new_inbox()
    }

    fn connection_state(&self) -> NetworkConnectionState {
        FakeNetwork::connection_state(self)
    }
}

fn test_worker(network: Arc<FakeNetwork>, group: &str, ttl: i64, discovery: bool) -> Worker {
    let transport = Arc::new(Transport::new(network.clone(), group));
    let mut config = WorkerConfig::new("nats://unused", group, "pid", ttl);
    if discovery {
        config = config.required_capabilities([ENGINE_INFO_CAPABILITY]);
    }
    Worker::new(
        config,
        Registry::new(),
        transport,
        Arc::new(DependencyMap::new()),
    )
    .with_delivery_network(network)
}

fn execute_payload(id: &str, version: i32) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "kind": "execute",
        "data": { "task": { "id": id, "version": version } }
    }))
    .unwrap()
}

async fn deliver_when_ready(network: &FakeNetwork, payload: Vec<u8>) {
    for _ in 0..100_000 {
        if network.deliver(payload.clone()) {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("delivery subscription did not become ready");
}

async fn wait_for_delivery_closed(network: &FakeNetwork) {
    for _ in 0..100_000 {
        if network.delivery_closed() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("delivery subscription did not close");
}

async fn settle() {
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
}

async fn advance(duration: Duration) {
    tokio::time::advance(duration).await;
    settle().await;
}

async fn advance_steps(total: Duration, step: Duration) {
    let mut remaining = total;
    while !remaining.is_zero() {
        let chunk = remaining.min(step);
        advance(chunk).await;
        remaining -= chunk;
    }
}

fn keep_time_manual() -> tokio::task::JoinHandle<()> {
    tokio::spawn(async {
        loop {
            tokio::task::yield_now().await;
        }
    })
}

struct RunningWorker {
    worker: Arc<Worker>,
    shutdown: Arc<Notify>,
    task: Option<tokio::task::JoinHandle<Result<()>>>,
}

impl RunningWorker {
    async fn start(worker: Worker) -> Self {
        Self::start_shared(Arc::new(worker)).await
    }

    async fn start_shared(worker: Arc<Worker>) -> Self {
        let shutdown = Arc::new(Notify::new());
        let task_worker = worker.clone();
        let task_shutdown = shutdown.clone();
        let task = tokio::spawn(async move {
            task_worker
                .start_until(async move { task_shutdown.notified().await })
                .await
        });
        Self {
            worker,
            shutdown,
            task: Some(task),
        }
    }

    async fn wait_for(&self, mut predicate: impl FnMut(WorkerReadiness) -> bool) {
        for _ in 0..100_000 {
            if predicate(self.worker.readiness()) {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!(
            "readiness condition not met; last value: {:?}",
            self.worker.readiness()
        );
    }

    async fn stop(&mut self) -> Result<()> {
        self.shutdown.notify_one();
        let task = self.task.take().unwrap();
        for _ in 0..100_000 {
            if task.is_finished() {
                return task.await.unwrap();
            }
            tokio::task::yield_now().await;
        }
        panic!("worker did not stop");
    }
}

impl Drop for RunningWorker {
    fn drop(&mut self) {
        self.shutdown.notify_one();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

async fn start_healthy(network: Arc<FakeNetwork>, ttl: i64) -> RunningWorker {
    let worker = test_worker(network, "readiness", ttl, true);
    let running = RunningWorker::start(worker).await;
    running
        .wait_for(|readiness| readiness == WorkerReadiness::Healthy)
        .await;
    running
}

#[test]
fn string_forms_match_the_contract() {
    assert_eq!(WorkerReadiness::Startup.as_str(), "startup");
    assert_eq!(WorkerReadiness::Healthy.as_str(), "healthy");
    assert_eq!(
        WorkerReadiness::Degraded {
            transport: WorkerTransport::Delivery
        }
        .as_str(),
        "degraded"
    );
    assert_eq!(WorkerReadiness::Draining { active: 1 }.as_str(), "draining");
    assert_eq!(
        WorkerReadiness::Closed {
            reason: WorkerClosedReason::Stopped
        }
        .as_str(),
        "closed"
    );
    assert_eq!(WorkerTransport::Delivery.as_str(), "delivery");
    assert_eq!(WorkerTransport::Request.as_str(), "request");
    assert_eq!(WorkerClosedReason::Stopped.as_str(), "stopped");
    assert_eq!(WorkerClosedReason::StartFailed.as_str(), "start_failed");
    assert_eq!(
        WorkerClosedReason::EngineIncompatible.as_str(),
        "engine_incompatible"
    );
    assert_eq!(
        WorkerClosedReason::ConnectionClosed.as_str(),
        "connection_closed"
    );
    assert_eq!(WorkerTransport::Delivery.to_string(), "delivery");
    assert_eq!(
        WorkerClosedReason::ConnectionClosed.to_string(),
        "connection_closed"
    );
}

#[tokio::test]
async fn startup_precedes_the_first_request_result() {
    let network = Arc::new(FakeNetwork::new());
    let worker = test_worker(network.clone(), "startup", 1_000, false);
    assert_eq!(worker.readiness(), WorkerReadiness::Startup);

    let mut running = RunningWorker::start(worker).await;
    for _ in 0..100_000 {
        if network.subscribe_calls() == 1 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(network.subscribe_calls(), 1);
    assert_eq!(running.worker.readiness(), WorkerReadiness::Startup);

    running.stop().await.unwrap();
    assert_eq!(
        running.worker.readiness(),
        WorkerReadiness::Closed {
            reason: WorkerClosedReason::Stopped
        }
    );
}

#[tokio::test]
async fn healthy_requires_delivery_and_a_successful_request_result() {
    let network = Arc::new(FakeNetwork::new());
    let mut running = start_healthy(network, 1_000).await;
    assert_eq!(running.worker.readiness(), WorkerReadiness::Healthy);
    running.stop().await.unwrap();
}

#[tokio::test]
async fn restart_clears_the_previous_closed_state() {
    let network = Arc::new(FakeNetwork::new());
    let worker = Arc::new(test_worker(network, "restart", 1_000, true));

    let mut first = RunningWorker::start_shared(worker.clone()).await;
    first
        .wait_for(|readiness| readiness == WorkerReadiness::Healthy)
        .await;
    first.stop().await.unwrap();
    assert_eq!(
        first.worker.readiness(),
        WorkerReadiness::Closed {
            reason: WorkerClosedReason::Stopped
        }
    );

    let mut second = RunningWorker::start_shared(worker).await;
    second
        .wait_for(|readiness| readiness == WorkerReadiness::Healthy)
        .await;
    assert_eq!(second.worker.readiness(), WorkerReadiness::Healthy);
    second.stop().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn delivery_drop_restores_after_a_resubscribe() {
    let _spinner = keep_time_manual();
    let network = Arc::new(FakeNetwork::new());
    let mut running = start_healthy(network.clone(), 1_000).await;
    assert_eq!(network.subscribe_calls(), 1);

    network.drop_delivery();
    settle().await;
    assert_eq!(
        running.worker.readiness(),
        WorkerReadiness::Degraded {
            transport: WorkerTransport::Delivery
        }
    );
    assert_eq!(network.subscribe_calls(), 1);
    advance_steps(Duration::from_millis(1_000), Duration::from_millis(100)).await;
    assert_eq!(network.subscribe_calls(), 1);

    network.restore_delivery();
    advance_steps(Duration::from_millis(12_000), Duration::from_millis(100)).await;
    running
        .wait_for(|readiness| readiness == WorkerReadiness::Healthy)
        .await;
    assert!(network.subscribe_calls() >= 2);
    running.stop().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn delivery_state_is_read_without_a_stream_end() {
    let _spinner = keep_time_manual();
    let network = Arc::new(FakeNetwork::new());
    let mut running = start_healthy(network.clone(), 1_000).await;

    network.disconnect_state_only();
    settle().await;
    assert_eq!(
        running.worker.readiness(),
        WorkerReadiness::Degraded {
            transport: WorkerTransport::Delivery
        }
    );

    network.restore_delivery();
    settle().await;
    assert_eq!(running.worker.readiness(), WorkerReadiness::Healthy);
    assert_eq!(network.subscribe_calls(), 1);
    running.stop().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn request_drop_restores_after_a_successful_liveness_request() {
    let _spinner = keep_time_manual();
    let network = Arc::new(FakeNetwork::new());
    let mut running = start_healthy(network.clone(), 1_000).await;

    network.set_request_down(true);
    advance_steps(Duration::from_millis(1_000), Duration::from_millis(100)).await;
    assert_eq!(
        running.worker.readiness(),
        WorkerReadiness::Degraded {
            transport: WorkerTransport::Request
        }
    );

    network.set_request_down(false);
    advance_steps(Duration::from_millis(2_000), Duration::from_millis(100)).await;
    assert_eq!(running.worker.readiness(), WorkerReadiness::Healthy);
    running.stop().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn delivery_precedes_request_when_both_are_down() {
    let _spinner = keep_time_manual();
    let network = Arc::new(FakeNetwork::new());
    let mut running = start_healthy(network.clone(), 1_000).await;

    network.set_request_down(true);
    network.drop_delivery();
    advance_steps(Duration::from_millis(1_000), Duration::from_millis(100)).await;
    assert_eq!(
        running.worker.readiness(),
        WorkerReadiness::Degraded {
            transport: WorkerTransport::Delivery
        }
    );

    network.restore_delivery();
    advance_steps(Duration::from_millis(12_000), Duration::from_millis(100)).await;
    assert_eq!(
        running.worker.readiness(),
        WorkerReadiness::Degraded {
            transport: WorkerTransport::Request
        }
    );

    network.set_request_down(false);
    advance_steps(Duration::from_millis(3_000), Duration::from_millis(100)).await;
    assert_eq!(running.worker.readiness(), WorkerReadiness::Healthy);
    running.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn draining_finishes_admitted_work_and_rejects_new_deliveries() {
    let network = Arc::new(FakeNetwork::new());
    let transport = Arc::new(Transport::new(network.clone(), "drain"));
    PromiseClient::new(transport.clone())
        .create(
            CreateOptions::new("drain-1", i64::MAX)
                .tag(
                    "workflow:target",
                    format!("nats://{}", worker_subject("drain")),
                )
                .tag("workflow:fn", "slow"),
        )
        .await
        .unwrap();
    PromiseClient::new(transport.clone())
        .create(
            CreateOptions::new("drain-2", i64::MAX)
                .tag(
                    "workflow:target",
                    format!("nats://{}", worker_subject("drain")),
                )
                .tag("workflow:fn", "slow"),
        )
        .await
        .unwrap();

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let mut registry = Registry::new();
    {
        let entered = entered.clone();
        let release = release.clone();
        let calls = calls.clone();
        registry.register("slow", move |_ctx, _args| {
            let entered = entered.clone();
            let release = release.clone();
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                entered.notify_one();
                release.notified().await;
                codec::encode(&"done")
            }
        });
    }
    let worker = Worker::new(
        WorkerConfig::new("nats://unused", "drain", "pid", 30_000),
        registry,
        transport.clone(),
        Arc::new(DependencyMap::new()),
    )
    .with_delivery_network(network.clone());
    let mut running = RunningWorker::start(worker).await;
    for _ in 0..100_000 {
        if network.subscribe_calls() == 1 {
            break;
        }
        tokio::task::yield_now().await;
    }

    deliver_when_ready(&network, execute_payload("drain-1", 0)).await;
    entered.notified().await;
    assert_eq!(running.worker.readiness(), WorkerReadiness::Healthy);

    running.shutdown.notify_one();
    running
        .wait_for(|readiness| readiness == WorkerReadiness::Draining { active: 1 })
        .await;
    wait_for_delivery_closed(&network).await;

    assert!(!network.deliver(execute_payload("drain-2", 0)));
    settle().await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    release.notify_one();
    running.stop().await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(network.request_count("task.fulfill"), 1);
    let task = PromiseClient::new(transport).get("drain-1").await.unwrap();
    assert_eq!(task.state, "resolved");
    assert_eq!(
        running.worker.readiness(),
        WorkerReadiness::Closed {
            reason: WorkerClosedReason::Stopped
        }
    );
}

#[tokio::test(start_paused = true)]
async fn application_owned_close_is_terminal() {
    let _spinner = keep_time_manual();
    let network = Arc::new(FakeNetwork::new());
    let mut running = start_healthy(network.clone(), 1_000).await;

    network.close_delivery();
    settle().await;
    assert_eq!(
        running.worker.readiness(),
        WorkerReadiness::Closed {
            reason: WorkerClosedReason::ConnectionClosed
        }
    );

    running.stop().await.unwrap();
    assert_eq!(
        running.worker.readiness(),
        WorkerReadiness::Closed {
            reason: WorkerClosedReason::ConnectionClosed
        }
    );
}

#[tokio::test(start_paused = true)]
async fn subscription_end_while_connected_is_terminal() {
    let _spinner = keep_time_manual();
    let network = Arc::new(FakeNetwork::new());
    let mut running = start_healthy(network.clone(), 1_000).await;

    network.drop_subscription();
    settle().await;
    assert_eq!(
        running.worker.readiness(),
        WorkerReadiness::Closed {
            reason: WorkerClosedReason::ConnectionClosed
        }
    );
    running.stop().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn close_during_reconnect_is_terminal() {
    let _spinner = keep_time_manual();
    let network = Arc::new(FakeNetwork::new());
    let mut running = start_healthy(network.clone(), 1_000).await;

    network.drop_delivery();
    settle().await;
    network.allow_subscribe_when_closed();
    network.close_delivery();
    advance_steps(Duration::from_millis(1_000), Duration::from_millis(100)).await;
    assert_eq!(
        running.worker.readiness(),
        WorkerReadiness::Closed {
            reason: WorkerClosedReason::ConnectionClosed
        }
    );
    assert_eq!(network.subscribe_calls(), 1);
    running.stop().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn subscribe_failure_during_reconnect_is_terminal() {
    let _spinner = keep_time_manual();
    let network = Arc::new(FakeNetwork::new());
    let mut running = start_healthy(network.clone(), 1_000).await;

    network.drop_delivery();
    settle().await;
    network.restore_delivery();
    network.set_subscribe_fails(true);
    advance_steps(Duration::from_millis(5_000), Duration::from_millis(100)).await;
    assert_eq!(
        running.worker.readiness(),
        WorkerReadiness::Closed {
            reason: WorkerClosedReason::ConnectionClosed
        }
    );
    running.stop().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn shutdown_during_reconnect_ends_stopped() {
    let _spinner = keep_time_manual();
    let network = Arc::new(FakeNetwork::new());
    let mut running = start_healthy(network.clone(), 1_000).await;

    network.drop_delivery();
    settle().await;
    running.shutdown.notify_one();
    running.stop().await.unwrap();
    assert_eq!(
        running.worker.readiness(),
        WorkerReadiness::Closed {
            reason: WorkerClosedReason::Stopped
        }
    );
}

#[tokio::test]
async fn subscribe_failure_reports_start_failed() {
    let network = Arc::new(FakeNetwork::new());
    network.set_subscribe_fails(true);
    let worker = test_worker(network, "start-failure", 1_000, false);
    let error = worker
        .start_until(std::future::pending::<()>())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("subscribe failed"));
    assert_eq!(
        worker.readiness(),
        WorkerReadiness::Closed {
            reason: WorkerClosedReason::StartFailed
        }
    );
}

#[tokio::test]
async fn owned_connect_failure_reports_start_failed() {
    let transport = Arc::new(Transport::new(
        Arc::new(LocalNetwork::new()),
        "owned-connect-failure",
    ));
    let worker = Worker::new(
        WorkerConfig::new("nats://127.0.0.1:1", "owned", "pid", 1_000),
        Registry::new(),
        transport,
        Arc::new(DependencyMap::new()),
    );
    let error = worker
        .start_until(std::future::pending::<()>())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("connection"));
    assert_eq!(
        worker.readiness(),
        WorkerReadiness::Closed {
            reason: WorkerClosedReason::StartFailed
        }
    );
}

#[tokio::test]
async fn missing_required_capabilities_report_engine_incompatible() {
    let network = Arc::new(FakeNetwork::new());
    network.set_engine_capabilities(Vec::new());
    let worker = test_worker(network, "incompatible", 1_000, true);
    let error = worker
        .start_until(std::future::pending::<()>())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("missing required capabilities"));
    assert_eq!(
        worker.readiness(),
        WorkerReadiness::Closed {
            reason: WorkerClosedReason::EngineIncompatible
        }
    );
}

#[tokio::test]
async fn discovery_transport_failure_reports_start_failed() {
    let network = Arc::new(FakeNetwork::new());
    network.set_request_down(true);
    let worker = test_worker(network, "discovery-failure", 1_000, true);
    let error = worker
        .start_until(std::future::pending::<()>())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("unavailable"));
    assert_eq!(
        worker.readiness(),
        WorkerReadiness::Closed {
            reason: WorkerClosedReason::StartFailed
        }
    );
}

#[tokio::test(start_paused = true)]
async fn no_liveness_request_precedes_the_first_request_result() {
    let _spinner = keep_time_manual();
    let network = Arc::new(FakeNetwork::new());
    let worker = test_worker(network.clone(), "no-probe", 1_000, false);
    let mut running = RunningWorker::start(worker).await;
    for _ in 0..100_000 {
        if network.subscribe_calls() == 1 {
            break;
        }
        tokio::task::yield_now().await;
    }

    advance(Duration::from_millis(5_000)).await;
    assert_eq!(network.probe_count(), 0);
    assert_eq!(running.worker.readiness(), WorkerReadiness::Startup);
    running.stop().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn first_task_result_starts_liveness() {
    let _spinner = keep_time_manual();
    let network = Arc::new(FakeNetwork::new());
    let transport = Arc::new(Transport::new(network.clone(), "first-result"));
    PromiseClient::new(transport.clone())
        .create(
            CreateOptions::new("first-result-task", i64::MAX)
                .tag(
                    "workflow:target",
                    format!("nats://{}", worker_subject("first-result")),
                )
                .tag("workflow:fn", "work"),
        )
        .await
        .unwrap();
    let mut registry = Registry::new();
    registry.register("work", |_ctx, _args| async move { codec::encode(&"done") });
    let worker = Worker::new(
        WorkerConfig::new("nats://unused", "first-result", "pid", 1_000),
        registry,
        transport,
        Arc::new(DependencyMap::new()),
    )
    .with_delivery_network(network.clone());
    let mut running = RunningWorker::start(worker).await;
    for _ in 0..100_000 {
        if network.subscribe_calls() == 1 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(network.probe_count(), 0);

    deliver_when_ready(&network, execute_payload("first-result-task", 0)).await;
    for _ in 0..100_000 {
        if network.request_count("task.fulfill") == 1 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(network.request_count("task.fulfill"), 1);

    advance_steps(Duration::from_millis(1_000), Duration::from_millis(100)).await;
    assert_eq!(network.probe_count(), 1);
    running.stop().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn liveness_runs_no_more_often_than_the_heartbeat_cadence() {
    let _spinner = keep_time_manual();
    let network = Arc::new(FakeNetwork::new());
    let mut running = start_healthy(network.clone(), 1_000).await;

    advance(Duration::from_millis(999)).await;
    assert_eq!(network.probe_count(), 0);
    advance(Duration::from_millis(1)).await;
    assert_eq!(network.probe_count(), 1);
    advance(Duration::from_millis(999)).await;
    assert_eq!(network.probe_count(), 1);
    advance(Duration::from_millis(1)).await;
    assert_eq!(network.probe_count(), 2);
    running.stop().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_recent_request_result_skips_the_liveness_tick() {
    let _spinner = keep_time_manual();
    let network = Arc::new(FakeNetwork::new());
    let mut running = start_healthy(network.clone(), 1_000).await;

    advance_steps(Duration::from_millis(400), Duration::from_millis(100)).await;
    running.worker.admit().await.unwrap();
    advance_steps(Duration::from_millis(600), Duration::from_millis(100)).await;
    assert_eq!(network.probe_count(), 0);

    advance_steps(Duration::from_millis(1_000), Duration::from_millis(100)).await;
    assert_eq!(network.probe_count(), 1);
    running.stop().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn liveness_never_overlaps_and_is_bounded_by_its_timeout() {
    let _spinner = keep_time_manual();
    let network = Arc::new(FakeNetwork::new());
    network.set_probe_block(true);
    let mut running = start_healthy(network.clone(), 1_000).await;

    advance(Duration::from_millis(1_000)).await;
    assert_eq!(network.probe_active(), 1);
    advance(Duration::from_millis(4_999)).await;
    assert_eq!(running.worker.readiness(), WorkerReadiness::Healthy);
    advance(Duration::from_millis(1)).await;
    assert_eq!(
        running.worker.readiness(),
        WorkerReadiness::Degraded {
            transport: WorkerTransport::Request
        }
    );
    assert_eq!(network.probe_active(), 0);

    advance(Duration::from_millis(10_000)).await;
    assert_eq!(network.probe_max_active(), 1);
    running.stop().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn liveness_stops_on_shutdown() {
    let _spinner = keep_time_manual();
    let network = Arc::new(FakeNetwork::new());
    let mut running = start_healthy(network.clone(), 1_000).await;

    advance(Duration::from_millis(1_000)).await;
    assert_eq!(network.probe_count(), 1);
    running.stop().await.unwrap();
    let stopped_at = network.probe_count();

    advance(Duration::from_millis(10_000)).await;
    assert_eq!(network.probe_count(), stopped_at);
    assert_eq!(
        running.worker.readiness(),
        WorkerReadiness::Closed {
            reason: WorkerClosedReason::Stopped
        }
    );
}

#[tokio::test(start_paused = true)]
async fn shutdown_aborts_an_in_flight_liveness_request() {
    let _spinner = keep_time_manual();
    let network = Arc::new(FakeNetwork::new());
    network.set_probe_block(true);
    let mut running = start_healthy(network.clone(), 1_000).await;

    advance(Duration::from_millis(1_000)).await;
    assert_eq!(network.probe_active(), 1);

    running.shutdown.notify_one();
    settle().await;
    assert_eq!(network.probe_active(), 0);
    running.stop().await.unwrap();
}

#[tokio::test]
async fn application_owned_network_remains_usable_after_stop() {
    let network = Arc::new(FakeNetwork::new());
    let mut running = start_healthy(network.clone(), 1_000).await;
    running.stop().await.unwrap();

    assert_eq!(
        network.connection_state(),
        NetworkConnectionState::Connected
    );
    assert!(network.subscribe("app.events").await.is_ok());
    let response = network
        .send(
            json!({
                "kind": "promise.get",
                "head": { "corrId": "after-stop", "version": VERSION },
                "data": { "id": "missing" }
            })
            .to_string(),
        )
        .await;
    assert!(response.is_ok());
}

#[tokio::test(start_paused = true)]
async fn reply_classes_decide_request_reachability() {
    let _spinner = keep_time_manual();
    let reachable = [200, 400, 404, 409, 422];
    let unreachable = [401, 403, 408, 429, 500, 503];

    for status in reachable {
        let network = Arc::new(FakeNetwork::new());
        let mut running = start_healthy(network.clone(), 1_000).await;
        network.set_probe_status(Some(status));
        advance(Duration::from_millis(1_000)).await;
        assert_eq!(
            running.worker.readiness(),
            WorkerReadiness::Healthy,
            "status {status} should be reachable"
        );
        running.stop().await.unwrap();
    }

    for status in unreachable {
        let network = Arc::new(FakeNetwork::new());
        let mut running = start_healthy(network.clone(), 1_000).await;
        network.set_probe_status(Some(status));
        advance(Duration::from_millis(1_000)).await;
        assert_eq!(
            running.worker.readiness(),
            WorkerReadiness::Degraded {
                transport: WorkerTransport::Request
            },
            "status {status} should be unreachable"
        );
        running.stop().await.unwrap();
    }

    let network = Arc::new(FakeNetwork::new());
    let mut running = start_healthy(network.clone(), 1_000).await;
    network.set_request_down(true);
    advance(Duration::from_millis(1_000)).await;
    assert_eq!(
        running.worker.readiness(),
        WorkerReadiness::Degraded {
            transport: WorkerTransport::Request
        }
    );
    running.stop().await.unwrap();

    let network = Arc::new(FakeNetwork::new());
    network.set_probe_block(true);
    let mut running = start_healthy(network.clone(), 1_000).await;
    advance(Duration::from_millis(1_000)).await;
    advance(Duration::from_millis(5_000)).await;
    assert_eq!(
        running.worker.readiness(),
        WorkerReadiness::Degraded {
            transport: WorkerTransport::Request
        }
    );
    running.stop().await.unwrap();
}

#[tokio::test]
async fn client_exposes_the_worker_readiness() {
    let network = Arc::new(FakeNetwork::new());
    let config = ClientConfig::new("nats://unused", "http://unused")
        .group("client-readiness")
        .ttl(1_000)
        .required_capabilities([ENGINE_INFO_CAPABILITY]);
    let client = Arc::new(Client::with_network(config, network.clone()));
    assert_eq!(client.readiness(), WorkerReadiness::Startup);

    let shutdown = Arc::new(Notify::new());
    let task_client = client.clone();
    let task_shutdown = shutdown.clone();
    let task = tokio::spawn(async move {
        task_client
            .start_until(async move { task_shutdown.notified().await })
            .await
    });
    for _ in 0..100_000 {
        if client.readiness() == WorkerReadiness::Healthy {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(client.readiness(), WorkerReadiness::Healthy);

    shutdown.notify_one();
    task.await.unwrap().unwrap();
    assert_eq!(
        client.readiness(),
        WorkerReadiness::Closed {
            reason: WorkerClosedReason::Stopped
        }
    );
}
